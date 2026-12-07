#import "bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <dlfcn.h>
#import <sys/file.h>

// Private CoreGraphics virtual display & AX window ID declarations
extern AXError _AXUIElementGetWindow(AXUIElementRef element, CGWindowID *windowID);

@interface CGVirtualDisplayDescriptor : NSObject
@property (nonatomic, strong) dispatch_queue_t queue;
@property (nonatomic, copy) NSString *name;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int vendorID;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic, copy) void (^terminationHandler)(id, id);
@end

@interface CGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property (nonatomic) unsigned int hiDPI;
@property (nonatomic, copy) NSArray<CGVirtualDisplayMode *> *modes;
@end

@interface CGVirtualDisplay : NSObject
@property (nonatomic, readonly) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

static void set_err(char *buf, size_t len, NSString *msg) {
    if (!buf || len == 0) return;
    const char *c = msg.UTF8String ?: "unknown macOS error";
    snprintf(buf, len, "%s", c);
}

static int allocate_display_slot(uint32_t *out_slot) {
    NSString *dir = [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Caches/terminal-app"];
    [[NSFileManager defaultManager] createDirectoryAtPath:dir withIntermediateDirectories:YES attributes:nil error:nil];
    for (uint32_t slot = 1; slot <= 8; slot++) {
        NSString *path = [dir stringByAppendingPathComponent:[NSString stringWithFormat:@"display-%u.lock", slot]];
        int fd = open(path.UTF8String, O_CREAT | O_RDWR | O_CLOEXEC, 0600);
        if (fd < 0) continue;
        if (flock(fd, LOCK_EX | LOCK_NB) == 0) {
            *out_slot = slot;
            return fd;
        }
        close(fd);
    }
    *out_slot = 1;
    return -1;
}

@interface TappStreamDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, assign) TappMacSession *owner;
@end

struct TappMacSession {
    pid_t app_pid;
    CGWindowID window_id;
    AXUIElementRef ax_window;
    bool launched_by_us;
    bool keep_running;
    bool shut_down;

    // Virtual display (optional)
    CGVirtualDisplay *virtual_display;
    int slot_lock_fd;
    CGRect display_bounds;
    CGRect window_frame;

    uint32_t width_px;
    uint32_t height_px;
    uint32_t scale;
    uint32_t fps;

    NSString *app_name;
    NSString *display_name;

    SCStream *stream;
    TappStreamDelegate *delegate;
    dispatch_queue_t capture_queue;

    // Latest captured RGBA8888 frame protected by lock
    NSLock *frame_lock;
    uint8_t *frame_buf;
    size_t frame_cap;
    size_t frame_len;
    uint32_t frame_w;
    uint32_t frame_h;
    bool frame_dirty;
};

@implementation TappStreamDelegate

- (void)stream:(SCStream *)stream
    didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
    ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sampleBuffer)) return;
    TappMacSession *s = self.owner;
    if (!s || s->shut_down) return;

    CVImageBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) return;

    CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    void *base = CVPixelBufferGetBaseAddress(pb);
    size_t w = CVPixelBufferGetWidth(pb);
    size_t h = CVPixelBufferGetHeight(pb);
    size_t bpr = CVPixelBufferGetBytesPerRow(pb);

    if (base && w > 0 && h > 0) {
        size_t needed = w * h * 4;
        [s->frame_lock lock];
        if (needed > s->frame_cap) {
            uint8_t *nb = (uint8_t *)realloc(s->frame_buf, needed);
            if (nb) {
                s->frame_buf = nb;
                s->frame_cap = needed;
            }
        }
        if (s->frame_buf && needed <= s->frame_cap) {
            // Keep raw BGRA directly — Rust NEON SIMD diffs BGRA and swizzles straight into /dev/shm!
            const uint8_t *src = (const uint8_t *)base;
            uint8_t *dst = s->frame_buf;
            size_t row_bytes = w * 4;
            if (bpr == row_bytes) {
                memcpy(dst, src, needed);
            } else {
                for (size_t y = 0; y < h; y++) {
                    memcpy(dst + y * row_bytes, src + y * bpr, row_bytes);
                }
            }
            s->frame_len = needed;
            s->frame_w = (uint32_t)w;
            s->frame_h = (uint32_t)h;
            s->frame_dirty = true;
        }
        [s->frame_lock unlock];
    }

    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
}

@end

static NSURL *resolve_macos_app_url(NSString *query) {
    NSFileManager *fm = [NSFileManager defaultManager];
    if ([query hasSuffix:@".app"] && [fm fileExistsAtPath:query]) {
        return [NSURL fileURLWithPath:query];
    }

    NSString *low = query.lowercaseString;
    if ([low isEqualToString:@"chrome"] || [low isEqualToString:@"google-chrome"] || [low isEqualToString:@"browser"]) {
        query = @"Google Chrome";
    } else if ([low isEqualToString:@"vscode"] || [low isEqualToString:@"code"]) {
        query = @"Visual Studio Code";
    } else if ([low isEqualToString:@"calc"]) {
        query = @"Calculator";
    }

    // Try bundle ID directly
    NSURL *byBundle = [[NSWorkspace sharedWorkspace] URLForApplicationWithBundleIdentifier:query];
    if (byBundle) return byBundle;

    NSArray<NSString *> *dirs = @[
        @"/Applications",
        @"/Applications/Utilities",
        @"/System/Applications",
        @"/System/Applications/Utilities",
        [NSHomeDirectory() stringByAppendingPathComponent:@"Applications"],
    ];

    NSString *targetApp = [query hasSuffix:@".app"] ? query : [query stringByAppendingString:@".app"];
    for (NSString *dir in dirs) {
        NSString *exact = [dir stringByAppendingPathComponent:targetApp];
        if ([fm fileExistsAtPath:exact]) {
            return [NSURL fileURLWithPath:exact];
        }
        NSArray<NSString *> *items = [fm contentsOfDirectoryAtPath:dir error:nil];
        for (NSString *item in items) {
            if (![item hasSuffix:@".app"]) continue;
            NSString *stem = [item substringToIndex:item.length - 4];
            if ([stem caseInsensitiveCompare:query] == NSOrderedSame) {
                return [NSURL fileURLWithPath:[dir stringByAppendingPathComponent:item]];
            }
        }
    }
    return nil;
}

static AXUIElementRef find_ax_window(pid_t pid, NSString *title_filter, CGWindowID *out_wid) {
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) return NULL;
    AXUIElementSetMessagingTimeout(app, 1.5f);
    CFTypeRef winsRef = NULL;
    AXError err = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, &winsRef);
    CFRelease(app);
    if (err != kAXErrorSuccess || !winsRef) return NULL;

    NSArray *wins = (__bridge_transfer NSArray *)winsRef;
    AXUIElementRef fallback = NULL;
    CGWindowID fallback_id = 0;

    for (id obj in wins) {
        AXUIElementRef w = (__bridge AXUIElementRef)obj;
        CGWindowID wid = 0;
        if (_AXUIElementGetWindow(w, &wid) != kAXErrorSuccess || wid == 0) continue;

        if (title_filter.length > 0) {
            CFTypeRef tRef = NULL;
            NSString *title = @"";
            if (AXUIElementCopyAttributeValue(w, kAXTitleAttribute, &tRef) == kAXErrorSuccess && tRef) {
                title = (__bridge_transfer NSString *)tRef;
            }
            if ([title rangeOfString:title_filter options:NSCaseInsensitiveSearch].location != NSNotFound) {
                CFRetain(w);
                *out_wid = wid;
                return w;
            }
        }
        if (!fallback) {
            fallback = w;
            fallback_id = wid;
        }
    }

    if (fallback && title_filter.length == 0) {
        CFRetain(fallback);
        *out_wid = fallback_id;
        return fallback;
    }
    return NULL;
}

static void ax_set_frame(AXUIElementRef win, CGRect frame) {
    if (!win) return;
    CGPoint pt = frame.origin;
    CGSize sz = frame.size;
    AXValueRef posVal = AXValueCreate(kAXValueTypeCGPoint, &pt);
    AXValueRef szVal = AXValueCreate(kAXValueTypeCGSize, &sz);
    if (posVal) {
        AXUIElementSetAttributeValue(win, kAXPositionAttribute, posVal);
        CFRelease(posVal);
    }
    if (szVal) {
        AXUIElementSetAttributeValue(win, kAXSizeAttribute, szVal);
        CFRelease(szVal);
    }
}

static CGRect ax_get_frame(AXUIElementRef win) {
    CGRect r = CGRectZero;
    if (!win) return r;
    CFTypeRef posRef = NULL, szRef = NULL;
    if (AXUIElementCopyAttributeValue(win, kAXPositionAttribute, &posRef) == kAXErrorSuccess && posRef) {
        AXValueGetValue((AXValueRef)posRef, kAXValueTypeCGPoint, &r.origin);
        CFRelease(posRef);
    }
    if (AXUIElementCopyAttributeValue(win, kAXSizeAttribute, &szRef) == kAXErrorSuccess && szRef) {
        AXValueGetValue((AXValueRef)szRef, kAXValueTypeCGSize, &r.size);
        CFRelease(szRef);
    }
    return r;
}

static CGVirtualDisplay *create_virtual_display(uint32_t w_pt, uint32_t h_pt, uint32_t scale, uint32_t fps, int *out_lock_fd) {
    Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
    Class vdCls = NSClassFromString(@"CGVirtualDisplay");
    if (!descCls || !modeCls || !settingsCls || !vdCls) {
        return nil;
    }

    uint32_t slot = 1;
    *out_lock_fd = allocate_display_slot(&slot);

    CGVirtualDisplayDescriptor *desc = [[descCls alloc] init];
    desc.queue = dispatch_queue_create("terminal-app.virtual-display", DISPATCH_QUEUE_SERIAL);
    desc.name = [NSString stringWithFormat:@"Terminal Pane %u", slot];
    desc.maxPixelsWide = 7680;
    desc.maxPixelsHigh = 4320;
    desc.sizeInMillimeters = CGSizeMake(600, 340);
    desc.vendorID = 0x3758;
    desc.productID = 0x7466;
    desc.serialNum = slot;

    CGVirtualDisplay *vd = [[vdCls alloc] initWithDescriptor:desc];
    if (!vd) return nil;

    uint32_t mw = MAX(w_pt, scale == 2 ? 1280u : 800u);
    uint32_t mh = MAX(h_pt, scale == 2 ? 800u : 600u);
    if (mw > 3840) mw = 3840;
    if (mh > 2160) mh = 2160;

    CGVirtualDisplaySettings *settings = [[settingsCls alloc] init];
    settings.hiDPI = (scale >= 2) ? 1 : 0;
    CGVirtualDisplayMode *m1 = [[modeCls alloc] initWithWidth:mw height:mh refreshRate:(double)(fps ?: 60)];
    if (fps != 60) {
        CGVirtualDisplayMode *m2 = [[modeCls alloc] initWithWidth:mw height:mh refreshRate:60.0];
        settings.modes = @[m1, m2];
    } else {
        settings.modes = @[m1];
    }

    if (![vd applySettings:settings]) {
        return nil;
    }

    // Place display out of the way (far bottom-right of all active displays)
    for (int i = 0; i < 60; i++) {
        if (CGDisplayBounds(vd.displayID).size.width > 0) break;
        usleep(20000);
    }

    CGDirectDisplayID active[16];
    uint32_t count = 0;
    CGGetActiveDisplayList(16, active, &count);
    CGFloat maxX = 0, maxY = 0;
    for (uint32_t i = 0; i < count; i++) {
        if (active[i] == vd.displayID) continue;
        CGRect b = CGDisplayBounds(active[i]);
        if (CGRectGetMaxX(b) > maxX) maxX = CGRectGetMaxX(b);
        if (CGRectGetMaxY(b) > maxY) maxY = CGRectGetMaxY(b);
    }
    CGDisplayConfigRef cfg = NULL;
    if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
        CGConfigureDisplayOrigin(cfg, vd.displayID, (int32_t)maxX, (int32_t)maxY);
        CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
    }
    return vd;
}

static bool start_sc_stream(TappMacSession *s, char *err_buf, size_t err_len) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block SCShareableContent *content = nil;
    __block NSError *scErr = nil;

    [SCShareableContent getShareableContentExcludingDesktopWindows:NO
                                               onScreenWindowsOnly:NO
                                                 completionHandler:^(SCShareableContent *c, NSError *e) {
        content = c;
        scErr = e;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));

    if (!content) {
        set_err(err_buf, err_len, scErr ? scErr.localizedDescription : @"Screen Recording permission required");
        return false;
    }

    SCWindow *targetWin = nil;
    for (SCWindow *w in content.windows) {
        if (w.windowID == s->window_id) {
            targetWin = w;
            break;
        }
    }

    SCContentFilter *filter = nil;
    SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
    cfg.pixelFormat = kCVPixelFormatType_32BGRA;
    cfg.colorSpaceName = kCGColorSpaceSRGB;
    cfg.showsCursor = NO;
    cfg.capturesAudio = NO;
    cfg.queueDepth = 4;
    cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)(s->fps ?: 60));
    cfg.width = MAX(2u, s->width_px);
    cfg.height = MAX(2u, s->height_px);

    if (s->virtual_display) {
        SCDisplay *scDisp = nil;
        for (SCDisplay *d in content.displays) {
            if (d.displayID == s->virtual_display.displayID) {
                scDisp = d;
                break;
            }
        }
        if (scDisp) {
            NSMutableArray<SCWindow *> *excluded = [NSMutableArray array];
            for (SCWindow *w in content.windows) {
                if (w.owningApplication.processID != s->app_pid) {
                    [excluded addObject:w];
                }
            }
            filter = [[SCContentFilter alloc] initWithDisplay:scDisp excludingWindows:excluded];
            CGRect db = CGDisplayBounds(s->virtual_display.displayID);
            cfg.sourceRect = CGRectMake(
                s->window_frame.origin.x - db.origin.x,
                s->window_frame.origin.y - db.origin.y,
                s->window_frame.size.width,
                s->window_frame.size.height
            );
        }
    }

    if (!filter) {
        if (!targetWin) {
            set_err(err_buf, err_len, @"Target window not found in ScreenCaptureKit");
            return false;
        }
        filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:targetWin];
    }

    s->delegate = [[TappStreamDelegate alloc] init];
    s->delegate.owner = s;
    s->capture_queue = dispatch_queue_create("terminal-app.capture", DISPATCH_QUEUE_SERIAL);
    s->stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:s->delegate];

    NSError *addErr = nil;
    if (![s->stream addStreamOutput:s->delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:s->capture_queue error:&addErr]) {
        set_err(err_buf, err_len, addErr ? addErr.localizedDescription : @"addStreamOutput failed");
        return false;
    }

    dispatch_semaphore_t startSem = dispatch_semaphore_create(0);
    __block NSError *startErr = nil;
    [s->stream startCaptureWithCompletionHandler:^(NSError *e) {
        startErr = e;
        dispatch_semaphore_signal(startSem);
    }];
    dispatch_semaphore_wait(startSem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));

    if (startErr) {
        set_err(err_buf, err_len, startErr.localizedDescription);
        return false;
    }
    return true;
}

TappMacSession *tapp_mac_launch(const TappMacLaunchOpts *opts, char *err_buf, size_t err_len) {
    @autoreleasepool {
        if (!AXIsProcessTrusted()) {
            set_err(err_buf, err_len, @"Allow your terminal (Rex/Ghostty/kitty) in System Settings > Privacy & Security > Accessibility");
            return NULL;
        }

        NSString *rawApp = opts->app_name ? [NSString stringWithUTF8String:opts->app_name] : @"";
        NSMutableArray<NSString *> *args = [NSMutableArray array];
        for (size_t i = 0; i < opts->app_args_len; i++) {
            if (opts->app_args[i]) {
                [args addObject:[NSString stringWithUTF8String:opts->app_args[i]]];
            }
        }

        // Bare URL opens in Google Chrome (or Safari fallback)
        if ([rawApp hasPrefix:@"http://"] || [rawApp hasPrefix:@"https://"] || [rawApp hasPrefix:@"file://"]) {
            [args insertObject:rawApp atIndex:0];
            rawApp = @"Google Chrome";
        }
        if (opts->app_mode && ([rawApp caseInsensitiveCompare:@"chrome"] == NSOrderedSame ||
                               [rawApp caseInsensitiveCompare:@"Google Chrome"] == NSOrderedSame ||
                               [rawApp caseInsensitiveCompare:@"Chromium"] == NSOrderedSame)) {
            for (NSUInteger i = 0; i < args.count; i++) {
                NSString *a = args[i];
                if ([a hasPrefix:@"http://"] || [a hasPrefix:@"https://"] || [a hasPrefix:@"file://"]) {
                    args[i] = [NSString stringWithFormat:@"--app=%@", a];
                    break;
                }
            }
        }

        NSURL *appURL = resolve_macos_app_url(rawApp);
        if (!appURL && [rawApp isEqualToString:@"Google Chrome"]) {
            appURL = resolve_macos_app_url(@"Safari");
        }
        if (!appURL) {
            set_err(err_buf, err_len, [NSString stringWithFormat:@"Couldn't find macOS application \"%@\"", rawApp]);
            return NULL;
        }

        uint32_t scale = opts->scale > 0 ? opts->scale : 2;
        uint32_t w_pt = MAX(120u, opts->width_px / scale);
        uint32_t h_pt = MAX(80u, opts->height_px / scale);

        TappMacSession *s = (TappMacSession *)calloc(1, sizeof(TappMacSession));
        s->slot_lock_fd = -1;
        s->width_px = opts->width_px;
        s->height_px = opts->height_px;
        s->scale = scale;
        uint32_t host_hz = 60;
        CGDisplayModeRef curMode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if (curMode) {
            double r = CGDisplayModeGetRefreshRate(curMode);
            if (r >= 100.0) host_hz = 120;
            else if (r >= 50.0) host_hz = (uint32_t)(r + 0.5);
            CGDisplayModeRelease(curMode);
        }
        s->fps = opts->fps ? MIN(opts->fps, host_hz) : host_hz;
        s->keep_running = opts->keep_running;
        s->frame_lock = [[NSLock alloc] init];

        if (!opts->no_virtual_display) {
            s->virtual_display = create_virtual_display(w_pt, h_pt, scale, s->fps, &s->slot_lock_fd);
            if (s->virtual_display) {
                s->display_bounds = CGDisplayBounds(s->virtual_display.displayID);
                s->display_name = [NSString stringWithFormat:@"CGVirtualDisplay:%u", s->virtual_display.displayID];
            }
        }
        if (!s->display_name) {
            s->display_bounds = CGDisplayBounds(CGMainDisplayID());
            s->display_name = @"window-capture";
        }

        // Check if already running (unless args given for Chrome, in which case launch a fresh window/instance)
        NSBundle *bundle = [NSBundle bundleWithURL:appURL];
        NSString *bundleID = bundle.bundleIdentifier;
        NSRunningApplication *running = nil;
        if (bundleID.length > 0 && args.count == 0) {
            running = [NSRunningApplication runningApplicationsWithBundleIdentifier:bundleID].firstObject;
        }

        if (running) {
            s->app_pid = running.processIdentifier;
            s->app_name = running.localizedName ?: rawApp;
            s->launched_by_us = false;
        } else {
            NSWorkspaceOpenConfiguration *openCfg = [NSWorkspaceOpenConfiguration configuration];
            openCfg.activates = NO;
            openCfg.hides = s->virtual_display != nil;
            openCfg.createsNewApplicationInstance = (args.count > 0);
            if (args.count > 0) {
                openCfg.arguments = args;
            }
            dispatch_semaphore_t launchSem = dispatch_semaphore_create(0);
            __block NSRunningApplication *launched = nil;
            __block NSError *launchErr = nil;
            [[NSWorkspace sharedWorkspace] openApplicationAtURL:appURL
                                                  configuration:openCfg
                                              completionHandler:^(NSRunningApplication *app, NSError *e) {
                launched = app;
                launchErr = e;
                dispatch_semaphore_signal(launchSem);
            }];
            dispatch_semaphore_wait(launchSem, dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_SEC));
            if (!launched) {
                set_err(err_buf, err_len, launchErr ? launchErr.localizedDescription : @"Failed to launch application");
                tapp_mac_shutdown(s);
                return NULL;
            }
            s->app_pid = launched.processIdentifier;
            s->app_name = launched.localizedName ?: rawApp;
            s->launched_by_us = true;
        }

        // Wait for an Accessibility window to appear
        NSString *titleFilter = opts->window_title ? [NSString stringWithUTF8String:opts->window_title] : nil;
        for (int i = 0; i < 120; i++) {
            s->ax_window = find_ax_window(s->app_pid, titleFilter, &s->window_id);
            if (s->ax_window) break;
            usleep(50000);
        }
        if (!s->ax_window) {
            set_err(err_buf, err_len, [NSString stringWithFormat:@"%@ opened no accessible window", s->app_name]);
            tapp_mac_shutdown(s);
            return NULL;
        }

        // Place & size window onto virtual display (or current screen)
        CGFloat topOffset = s->virtual_display ? 0.0 : 40.0;
        s->window_frame = CGRectMake(s->display_bounds.origin.x, s->display_bounds.origin.y + topOffset, w_pt, h_pt);
        ax_set_frame(s->ax_window, s->window_frame);
        [[NSRunningApplication runningApplicationWithProcessIdentifier:s->app_pid] unhide];
        usleep(40000);
        CGRect actual = ax_get_frame(s->ax_window);
        if (actual.size.width > 20 && actual.size.height > 20) {
            s->window_frame = actual;
        }

        if (!start_sc_stream(s, err_buf, err_len)) {
            tapp_mac_shutdown(s);
            return NULL;
        }

        return s;
    }
}

void tapp_mac_get_info(TappMacSession *s, TappMacInfo *out_info) {
    if (!s || !out_info) return;
    memset(out_info, 0, sizeof(*out_info));
    out_info->app_pid = (uint32_t)s->app_pid;
    out_info->window_id = (uint64_t)s->window_id;
    out_info->width_px = s->width_px;
    out_info->height_px = s->height_px;
    out_info->scale = s->scale;
    snprintf(out_info->app_name, sizeof(out_info->app_name), "%s", s->app_name.UTF8String ?: "");
    snprintf(out_info->display_name, sizeof(out_info->display_name), "%s", s->display_name.UTF8String ?: "");
}

bool tapp_mac_get_window_title(TappMacSession *s, char *buf, size_t len) {
    if (!s || !s->ax_window || !buf || len == 0) return false;
    @autoreleasepool {
        CFTypeRef tRef = NULL;
        if (AXUIElementCopyAttributeValue(s->ax_window, kAXTitleAttribute, &tRef) == kAXErrorSuccess && tRef) {
            NSString *title = (__bridge_transfer NSString *)tRef;
            if (title.length > 0 && title.UTF8String) {
                snprintf(buf, len, "%s", title.UTF8String);
                return true;
            }
        }
        return false;
    }
}

bool tapp_mac_poll_dirty(TappMacSession *s) {
    if (!s) return false;
    [s->frame_lock lock];
    bool d = s->frame_dirty;
    [s->frame_lock unlock];
    return d;
}

int64_t tapp_mac_copy_frame(TappMacSession *s, uint8_t *out_buf, size_t cap, uint32_t *out_w, uint32_t *out_h) {
    if (!s) return 0;
    [s->frame_lock lock];
    size_t len = s->frame_len;
    if (len == 0 || !s->frame_buf) {
        [s->frame_lock unlock];
        return 0;
    }
    if (cap < len) {
        [s->frame_lock unlock];
        return -(int64_t)len;
    }
    memcpy(out_buf, s->frame_buf, len);
    if (out_w) *out_w = s->frame_w;
    if (out_h) *out_h = s->frame_h;
    s->frame_dirty = false;
    [s->frame_lock unlock];
    return (int64_t)len;
}

bool tapp_mac_resize(TappMacSession *s, uint32_t width_px, uint32_t height_px) {
    if (!s || s->shut_down) return false;
    @autoreleasepool {
        s->width_px = MAX(64u, width_px);
        s->height_px = MAX(64u, height_px);
        uint32_t w_pt = MAX(64u, s->width_px / s->scale);
        uint32_t h_pt = MAX(64u, s->height_px / s->scale);
        s->window_frame.size = CGSizeMake(w_pt, h_pt);
        ax_set_frame(s->ax_window, s->window_frame);

        if (s->stream) {
            SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
            cfg.pixelFormat = kCVPixelFormatType_32BGRA;
            cfg.colorSpaceName = kCGColorSpaceSRGB;
            cfg.showsCursor = NO;
            cfg.capturesAudio = NO;
            cfg.queueDepth = 4;
            cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)(s->fps ?: 60));
            cfg.width = s->width_px;
            cfg.height = s->height_px;
            if (s->virtual_display) {
                CGRect db = CGDisplayBounds(s->virtual_display.displayID);
                cfg.sourceRect = CGRectMake(
                    s->window_frame.origin.x - db.origin.x,
                    s->window_frame.origin.y - db.origin.y,
                    s->window_frame.size.width,
                    s->window_frame.size.height
                );
            }
            [s->stream updateConfiguration:cfg completionHandler:^(NSError *e) { (void)e; }];
        }
        return true;
    }
}

void tapp_mac_inject_mouse(TappMacSession *s, int32_t x_px, int32_t y_px, int32_t kind, int32_t button, int32_t scroll_dx, int32_t scroll_dy) {
    if (!s || s->shut_down) return;
    CGPoint pt = CGPointMake(
        s->window_frame.origin.x + (CGFloat)x_px / (CGFloat)s->scale,
        s->window_frame.origin.y + (CGFloat)y_px / (CGFloat)s->scale
    );

    CGEventRef ev = NULL;
    if (kind == 3) {
        // Pixel-unit scroll for silky ProMotion smooth scrolling on macOS
        ev = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitPixel, 2, scroll_dy * 18, scroll_dx * 18);
        if (ev) CGEventSetLocation(ev, pt);
    } else {
        CGMouseButton mb = (button == 2) ? kCGMouseButtonRight : (button == 1 ? kCGMouseButtonCenter : kCGMouseButtonLeft);
        CGEventType type = kCGEventMouseMoved;
        if (kind == 1) {
            type = (button == 2) ? kCGEventRightMouseDown : (button == 1 ? kCGEventOtherMouseDown : kCGEventLeftMouseDown);
        } else if (kind == 2) {
            type = (button == 2) ? kCGEventRightMouseUp : (button == 1 ? kCGEventOtherMouseUp : kCGEventLeftMouseUp);
        }
        ev = CGEventCreateMouseEvent(NULL, type, pt, mb);
    }
    if (ev) {
        CGEventPostToPid(s->app_pid, ev);
        CFRelease(ev);
    }
}

void tapp_mac_inject_key(TappMacSession *s, uint16_t vk, uint32_t unicode_cp, uint32_t mods, int32_t kind) {
    if (!s || s->shut_down) return;
    CGEventFlags flags = 0;
    if (mods & 1) flags |= kCGEventFlagMaskShift;
    if (mods & 2) flags |= kCGEventFlagMaskAlternate;
    if (mods & 4) flags |= kCGEventFlagMaskControl;
    if (mods & 8) flags |= kCGEventFlagMaskCommand;

    bool doDown = (kind == 0 || kind == 1);
    bool doUp = (kind == 0 || kind == 2);

    UniChar utf16[2];
    UniCharCount utf16_len = 0;
    if (unicode_cp >= 0x20 && unicode_cp <= 0xFFFF) {
        utf16[0] = (UniChar)unicode_cp;
        utf16_len = 1;
    }

    if (doDown) {
        CGEventRef ev = CGEventCreateKeyboardEvent(NULL, (CGKeyCode)vk, true);
        if (ev) {
            CGEventSetFlags(ev, flags);
            if (utf16_len > 0 && !(mods & (4 | 8))) {
                CGEventKeyboardSetUnicodeString(ev, utf16_len, utf16);
            }
            CGEventPostToPid(s->app_pid, ev);
            CFRelease(ev);
        }
    }
    if (doUp) {
        CGEventRef ev = CGEventCreateKeyboardEvent(NULL, (CGKeyCode)vk, false);
        if (ev) {
            CGEventSetFlags(ev, flags);
            CGEventPostToPid(s->app_pid, ev);
            CFRelease(ev);
        }
    }
}

void tapp_mac_inject_text(TappMacSession *s, const char *utf8_text) {
    if (!s || !utf8_text || s->shut_down) return;
    @autoreleasepool {
        NSString *str = [NSString stringWithUTF8String:utf8_text];
        for (NSUInteger i = 0; i < str.length; i++) {
            UniChar ch = [str characterAtIndex:i];
            if (ch == '\n' || ch == '\r') {
                tapp_mac_inject_key(s, 36, 0, 0, 0);
            } else {
                tapp_mac_inject_key(s, 0, ch, 0, 0);
            }
            usleep(4000);
        }
    }
}

bool tapp_mac_is_alive(TappMacSession *s) {
    if (!s || s->shut_down) return false;
    @autoreleasepool {
        NSRunningApplication *app = [NSRunningApplication runningApplicationWithProcessIdentifier:s->app_pid];
        if (!app || app.isTerminated) return false;
        return true;
    }
}

void tapp_mac_shutdown(TappMacSession *s) {
    if (!s) return;
    @autoreleasepool {
        if (!s->shut_down) {
            s->shut_down = true;
            if (s->stream) {
                dispatch_semaphore_t sem = dispatch_semaphore_create(0);
                [s->stream stopCaptureWithCompletionHandler:^(NSError *e) {
                    (void)e;
                    dispatch_semaphore_signal(sem);
                }];
                dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC));
                s->stream = nil;
            }
            if (s->launched_by_us && !s->keep_running && s->app_pid > 0) {
                [[NSRunningApplication runningApplicationWithProcessIdentifier:s->app_pid] terminate];
            }
            if (s->ax_window) {
                CFRelease(s->ax_window);
                s->ax_window = NULL;
            }
            s->virtual_display = nil;
            if (s->slot_lock_fd >= 0) {
                close(s->slot_lock_fd);
                s->slot_lock_fd = -1;
            }
        }
        if (s->frame_buf) {
            free(s->frame_buf);
            s->frame_buf = NULL;
        }
        free(s);
    }
}

char *tapp_mac_list_apps_json(void) {
    @autoreleasepool {
        NSMutableSet<NSString *> *seen = [NSMutableSet set];
        NSMutableArray<NSDictionary *> *items = [NSMutableArray array];

        for (NSRunningApplication *app in [NSWorkspace sharedWorkspace].runningApplications) {
            if (app.activationPolicy != NSApplicationActivationPolicyRegular) continue;
            NSString *name = app.localizedName;
            if (name.length > 0 && ![seen containsObject:name]) {
                [seen addObject:name];
                [items addObject:@{
                    @"name": name,
                    @"command": app.bundleURL.path ?: name,
                    @"running": @YES,
                }];
            }
        }

        NSFileManager *fm = [NSFileManager defaultManager];
        NSArray<NSString *> *dirs = @[
            @"/Applications",
            @"/Applications/Utilities",
            @"/System/Applications",
            @"/System/Applications/Utilities",
            [NSHomeDirectory() stringByAppendingPathComponent:@"Applications"],
        ];
        for (NSString *dir in dirs) {
            for (NSString *f in [fm contentsOfDirectoryAtPath:dir error:nil]) {
                if (![f hasSuffix:@".app"]) continue;
                NSString *name = [f substringToIndex:f.length - 4];
                if (![seen containsObject:name]) {
                    [seen addObject:name];
                    [items addObject:@{
                        @"name": name,
                        @"command": [dir stringByAppendingPathComponent:f],
                        @"running": @NO,
                    }];
                }
            }
        }

        NSData *json = [NSJSONSerialization dataWithJSONObject:items options:0 error:nil];
        if (!json) return strdup("[]");
        char *out = (char *)malloc(json.length + 1);
        memcpy(out, json.bytes, json.length);
        out[json.length] = '\0';
        return out;
    }
}

uint32_t tapp_mac_check_permissions(bool prompt) {
    uint32_t mask = 0;
    @autoreleasepool {
        NSDictionary *opts = prompt ? @{(__bridge id)kAXTrustedCheckOptionPrompt: @YES} : @{};
        if (AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts)) {
            mask |= 1;
        }
        if (CGPreflightScreenCaptureAccess()) {
            mask |= 2;
        }
    }
    return mask;
}
