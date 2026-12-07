#ifndef TERMINAL_APP_MACOS_BRIDGE_H
#define TERMINAL_APP_MACOS_BRIDGE_H

#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct TappMacSession TappMacSession;

typedef struct {
    const char *app_name;
    const char *const *app_args;
    size_t app_args_len;
    const char *window_title;
    uint32_t width_px;
    uint32_t height_px;
    uint32_t scale;
    uint32_t fps;
    bool keep_running;
    bool no_virtual_display;
    bool app_mode;
} TappMacLaunchOpts;

typedef struct {
    uint32_t app_pid;
    uint64_t window_id;
    uint32_t width_px;
    uint32_t height_px;
    uint32_t scale;
    char app_name[256];
    char display_name[128];
} TappMacInfo;

TappMacSession *tapp_mac_launch(const TappMacLaunchOpts *opts, char *err_buf, size_t err_len);
void tapp_mac_get_info(TappMacSession *s, TappMacInfo *out_info);
bool tapp_mac_get_window_title(TappMacSession *s, char *buf, size_t len);
bool tapp_mac_poll_dirty(TappMacSession *s);
/// Copies latest RGBA8888 frame into `out_buf` (capacity `cap`).
/// Returns byte count copied (>0) on success, 0 if no frame yet, or negative required size if `cap` is too small.
int64_t tapp_mac_copy_frame(TappMacSession *s, uint8_t *out_buf, size_t cap, uint32_t *out_w, uint32_t *out_h);
bool tapp_mac_resize(TappMacSession *s, uint32_t width_px, uint32_t height_px);
/// kind: 0=move, 1=down, 2=up, 3=scroll; button: 0=left, 1=middle, 2=right; scroll_dx/dy for kind=3
void tapp_mac_inject_mouse(TappMacSession *s, int32_t x_px, int32_t y_px, int32_t kind, int32_t button, int32_t scroll_dx, int32_t scroll_dy);
/// kind: 0=tap, 1=down, 2=up; mods bitmask: 1=shift, 2=alt, 4=ctrl, 8=cmd
void tapp_mac_inject_key(TappMacSession *s, uint16_t vk, uint32_t unicode_cp, uint32_t mods, int32_t kind);
void tapp_mac_inject_text(TappMacSession *s, const char *utf8_text);
bool tapp_mac_is_alive(TappMacSession *s);
void tapp_mac_shutdown(TappMacSession *s);

/// Returns a newly allocated JSON string (`free()` by caller) of macOS apps.
char *tapp_mac_list_apps_json(void);
/// Checks macOS permissions: bit 0 = Accessibility, bit 1 = Screen Recording.
uint32_t tapp_mac_check_permissions(bool prompt);

#ifdef __cplusplus
}
#endif

#endif
