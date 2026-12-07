//! High-FPS (60-120fps) 3-stage interactive session pipeline:
//!
//! 1. **Real-time Input Thread (`tapp-input`)**: blocking `read(STDIN_FILENO)` with 0ms lag,
//!    coalesces redundant `MouseKind::Move` bursts, wakes the main loop via self-pipe (<10us).
//! 2. **Event & Capture Loop (main thread)**: `poll()` over `[input_wake_fd, X11 XDamage fd, IPC fd]`
//!    with exact sub-millisecond `1/fps` frame pacing, batched X11 input flush, smooth scroll window,
//!    and native BGRA capture.
//! 3. **Async `FramePump` Render Thread (`tapp-render`)**: zero-copy buffer recycling, hardware
//!    AVX2/NEON SIMD diff + direct POSIX `/dev/shm` swizzle (or RGB24+zlib direct stream), dropping
//!    intermediate frames if the PTY ever backpressures.

use std::collections::VecDeque;
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::agent::{self, AgentRequest, AgentResponse, PaneMeta, PaneServer};
use crate::backend::{self, LaunchConfig};
use crate::input::{InputParser, KeyEventKind, Modifiers, MouseButton, MouseKind, TermEvent};
use crate::pump::{FramePump, ResetSpec};
use crate::simd;
use crate::tty::{TransportPref, Tty};
use crate::viewport::{self, ClientFormFactor};
use crate::{app_log, debug_log};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static WINCH_RECEIVED: AtomicBool = AtomicBool::new(false);

const MAX_CANVAS_W: usize = 4096;
const MAX_CANVAS_H: usize = 4096;

extern "C" fn handle_term_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

extern "C" fn handle_winch_signal(_sig: libc::c_int) {
    WINCH_RECEIVED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    WINCH_RECEIVED.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(libc::SIGINT, handle_term_signal as *const () as usize);
        libc::signal(libc::SIGTERM, handle_term_signal as *const () as usize);
        libc::signal(libc::SIGHUP, handle_term_signal as *const () as usize);
        libc::signal(libc::SIGWINCH, handle_winch_signal as *const () as usize);
    }
}

pub struct SessionOptions {
    pub app: String,
    pub app_args: Vec<String>,
    pub fps: u32,
    pub transport: TransportPref,
    pub no_hover: bool,
    pub keep_running: bool,
    pub no_virtual_display: bool,
    pub app_mode: bool,
    pub mobile: bool,
    pub window_title: Option<String>,
    pub display_override: Option<String>,
    pub profile_dir: Option<String>,
    pub dpr: Option<f32>,
}

struct InputQueue {
    events: VecDeque<TermEvent>,
    eof: bool,
}

impl InputQueue {
    fn push_coalesced(&mut self, ev: TermEvent) {
        if let TermEvent::Mouse {
            kind: MouseKind::Move,
            ..
        } = ev
        {
            if let Some(TermEvent::Mouse {
                kind: MouseKind::Move,
                ..
            }) = self.events.back()
            {
                // Replace redundant consecutive hover/drag moves with latest coordinates
                *self.events.back_mut().unwrap() = ev;
                return;
            }
        }
        self.events.push_back(ev);
    }
}

struct WakePipe {
    read_fd: RawFd,
    write_fd: RawFd,
}

impl WakePipe {
    fn new() -> Result<Self, String> {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(format!("pipe failed: {}", std::io::Error::last_os_error()));
        }
        unsafe {
            for fd in fds {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                let fd_flags = libc::fcntl(fd, libc::F_GETFD);
                libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
            }
        }
        Ok(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            let n = unsafe {
                libc::read(
                    self.read_fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

pub fn run(opts: SessionOptions) -> Result<(), String> {
    let tty = Arc::new(Tty::new());
    if !tty.is_tty() {
        return Err("run `terminal-app open` inside an interactive terminal pane (Rex, Ghostty, or kitty)".into());
    }

    tty.enter_raw()
        .map_err(|e| format!("failed to enter raw terminal mode: {e}"))?;
    install_signal_handlers();

    let transport = tty.probe_kitty_transport(opts.transport).ok_or_else(|| {
        tty.restore_raw();
        "this terminal doesn't support the Kitty graphics protocol; run in Rex, Ghostty, or kitty"
            .to_string()
    })?;
    let kitty_kbd = tty.probe_kitty_keyboard();

    tty.enter_ui(kitty_kbd);

    let size = tty.size();
    let client_hint = viewport::query_rex_client_hint(size);
    let launch_dpr = viewport::choose_launch_dpr(size, &client_hint, opts.dpr, opts.mobile);
    let mut vp = viewport::compute_viewport(
        size,
        &client_hint,
        launch_dpr,
        opts.dpr,
        opts.mobile,
        MAX_CANVAS_W,
        MAX_CANVAS_H,
    );

    tty.write_str(&format!(
        "\x1b[H Launching {} ({}x{} CSS @ {:.1}x, {}fps, {:?})  ·  ctrl+q: close  ·  ctrl+esc: pause",
        opts.app, vp.logical_w, vp.logical_h, vp.target_dpr, opts.fps, transport
    ));

    let target_fps = opts.fps.clamp(1, 240);
    let launch_cfg = LaunchConfig {
        app: opts.app.clone(),
        app_args: opts.app_args.clone(),
        width: vp.render_w as u32,
        height: vp.render_h as u32,
        dpr: launch_dpr,
        fps: target_fps,
        app_mode: opts.app_mode,
        mobile_ua: opts.mobile || vp.form_factor == ClientFormFactor::Mobile,
        window_title: opts.window_title.clone(),
        keep_running: opts.keep_running,
        no_virtual_display: opts.no_virtual_display,
        display_override: opts.display_override.clone(),
        profile_dir: opts.profile_dir.clone(),
    };

    let mut backend = match backend::launch_backend(launch_cfg) {
        Ok(b) => b,
        Err(e) => {
            tty.leave_ui(kitty_kbd);
            tty.restore_raw();
            return Err(e);
        }
    };

    let info = backend.info();
    let app_slug = normalize_app_slug(&info.app_name);
    set_process_comm(&app_slug);
    tty.set_window_title(&info.app_name);
    tty.set_program_status(&app_slug, "idle", Some(&info.app_name));

    app_log!(
        "session started app=\"{}\" pid={} display={} pane={}x{} render={}x{} logical={}x{} launch_dpr={:.1} target_dpr={:.1} fps={} client={}:{} ({:?}) transport={:?} kitty_kbd={}",
        info.app_name,
        info.app_pid,
        info.display,
        vp.pane_w,
        vp.pane_h,
        vp.render_w,
        vp.render_h,
        vp.logical_w,
        vp.logical_h,
        vp.launch_dpr,
        vp.target_dpr,
        target_fps,
        client_hint.platform,
        client_hint.label,
        vp.form_factor,
        transport,
        kitty_kbd
    );

    let pane_server = PaneServer::bind(PaneMeta {
        pid: std::process::id(),
        app_pid: info.app_pid,
        app: info.app_name.clone(),
        window_id: info.window_id,
        width: vp.render_w as u32,
        height: vp.render_h as u32,
        logical_width: vp.logical_w,
        logical_height: vp.logical_h,
        dpr: vp.target_dpr,
        display: info.display.clone(),
        block: std::env::var("REX_BLOCK").ok(),
        socket: String::new(),
    })
    .ok();

    let mut pump = FramePump::spawn(
        Arc::clone(&tty),
        transport,
        ResetSpec {
            cell_w: vp.render_cell_w,
            cell_h: vp.render_cell_h,
            pane_w: vp.render_w,
            pane_h: vp.render_h,
            cols: vp.cols,
            rows: vp.rows,
            use_cell_fit: vp.use_cell_fit,
        },
    );

    // Spawn dedicated real-time stdin input thread (0ms read latency, coalesced mouse moves)
    let wake_pipe = WakePipe::new()?;
    let wake_write_fd = wake_pipe.write_fd;
    let input_queue = Arc::new(Mutex::new(InputQueue {
        events: VecDeque::with_capacity(64),
        eof: false,
    }));
    let input_q_thread = Arc::clone(&input_queue);
    let _input_thread = thread::Builder::new()
        .name("tapp-input".into())
        .spawn(move || {
            let mut parser = InputParser::new();
            let mut buf = [0u8; 4096];
            while !STOP_REQUESTED.load(Ordering::Relaxed) {
                let mut pfd = libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
                if rc <= 0 {
                    continue;
                }
                if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
                    && (pfd.revents & libc::POLLIN) == 0
                {
                    let mut q = input_q_thread.lock().unwrap();
                    q.eof = true;
                    let b = [1u8];
                    unsafe {
                        libc::write(wake_write_fd, b.as_ptr() as *const libc::c_void, 1);
                    }
                    break;
                }
                let n = unsafe {
                    libc::read(
                        libc::STDIN_FILENO,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    let mut q = input_q_thread.lock().unwrap();
                    q.eof = true;
                    let b = [1u8];
                    unsafe {
                        libc::write(wake_write_fd, b.as_ptr() as *const libc::c_void, 1);
                    }
                    break;
                }
                if n == 0 {
                    let mut q = input_q_thread.lock().unwrap();
                    q.eof = true;
                    let b = [1u8];
                    unsafe {
                        libc::write(wake_write_fd, b.as_ptr() as *const libc::c_void, 1);
                    }
                    break;
                }
                let events = parser.feed(&buf[..n as usize]);
                if !events.is_empty() {
                    let mut q = input_q_thread.lock().unwrap();
                    for ev in events {
                        q.push_coalesced(ev);
                    }
                    drop(q);
                    let b = [1u8];
                    unsafe {
                        libc::write(wake_write_fd, b.as_ptr() as *const libc::c_void, 1);
                    }
                }
            }
        });

    let mut capture_buf: Vec<u8> = Vec::with_capacity(vp.render_w * vp.render_h * 4);
    let mut local_events: Vec<TermEvent> = Vec::with_capacity(64);
    let frame_interval = Duration::from_nanos(1_000_000_000 / (target_fps as u64));
    let heartbeat_interval = Duration::from_millis(250);
    let client_poll_interval = Duration::from_secs(2);
    // Keep high-FPS capture active briefly after scroll/input for smooth compositor deceleration
    let active_anim_window = Duration::from_millis(450);

    let mut next_frame_at = Instant::now();
    let mut last_heartbeat = Instant::now();
    let mut last_client_poll = Instant::now();
    let mut last_stats = Instant::now();
    let mut active_until = Instant::now() + Duration::from_secs(2);
    let mut last_scroll_at = Instant::now() - Duration::from_secs(10);
    let mut scroll_streak: u32 = 0;

    let mut last_size = size;
    let mut last_client = client_hint;
    let mut last_win_title = info.app_name.clone();
    let mut last_title_poll = Instant::now();
    let mut input_paused = false;
    let mut dirty = true;

    let backend_fd = backend.poll_fd();
    let ipc_fd = pane_server.as_ref().map(|s| s.poll_fd());

    while !STOP_REQUESTED.load(Ordering::Relaxed) {
        let now = Instant::now();

        // 1. Handle terminal resize (SIGWINCH, missed early resize, or Rex client switch)
        let winch = WINCH_RECEIVED.swap(false, Ordering::SeqCst);
        if winch || now.duration_since(last_heartbeat) >= heartbeat_interval {
            let new_size = tty.size();
            let size_changed = new_size != last_size;
            let client_changed = if size_changed || now.duration_since(last_client_poll) >= client_poll_interval {
                last_client_poll = now;
                let fresh = viewport::query_rex_client_hint(new_size);
                if fresh != last_client {
                    last_client = fresh;
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if size_changed || client_changed {
                last_size = new_size;
                let new_vp = viewport::compute_viewport(
                    new_size,
                    &last_client,
                    launch_dpr,
                    opts.dpr,
                    opts.mobile,
                    MAX_CANVAS_W,
                    MAX_CANVAS_H,
                );
                if new_vp != vp {
                    vp = new_vp;
                    let _ = backend.resize(vp.render_w as u32, vp.render_h as u32);
                    pump.reset(ResetSpec {
                        cell_w: vp.render_cell_w,
                        cell_h: vp.render_cell_h,
                        pane_w: vp.render_w,
                        pane_h: vp.render_h,
                        cols: vp.cols,
                        rows: vp.rows,
                        use_cell_fit: vp.use_cell_fit,
                    });
                    if let Some(ref srv) = pane_server {
                        srv.update_viewport(
                            vp.render_w as u32,
                            vp.render_h as u32,
                            vp.logical_w,
                            vp.logical_h,
                            vp.target_dpr,
                        );
                    }
                    dirty = true;
                    active_until = Instant::now() + active_anim_window;
                    app_log!(
                        "resized viewport pane={}x{} ({}x{} cells) -> render={}x{} logical={}x{} @ {:.1}x ({:?}, fit={})",
                        vp.pane_w,
                        vp.pane_h,
                        vp.cols,
                        vp.rows,
                        vp.render_w,
                        vp.render_h,
                        vp.logical_w,
                        vp.logical_h,
                        vp.target_dpr,
                        vp.form_factor,
                        vp.use_cell_fit
                    );
                }
            }
        }

        // 2. Drain & batch-inject all queued input events (0ms latency!)
        wake_pipe.drain();
        let eof = {
            let mut q = input_queue.lock().unwrap();
            local_events.extend(q.events.drain(..));
            q.eof
        };
        if eof {
            break;
        }
        if !local_events.is_empty() {
            backend.begin_input_batch();
            for ev in local_events.drain(..) {
                match ev {
                    TermEvent::Quit => {
                        STOP_REQUESTED.store(true, Ordering::SeqCst);
                        break;
                    }
                    TermEvent::TogglePassthrough => {
                        input_paused = !input_paused;
                        debug_log!("input passthrough paused={input_paused}");
                    }
                    TermEvent::Focus(_) => {}
                    TermEvent::Mouse { x, y, kind, mods } => {
                        if input_paused {
                            continue;
                        }
                        if opts.no_hover && kind == MouseKind::Move {
                            continue;
                        }
                        let (rx, ry) = vp.map_terminal_to_render(x, y);
                        let is_scroll = matches!(
                            kind,
                            MouseKind::ScrollUp
                                | MouseKind::ScrollDown
                                | MouseKind::ScrollLeft
                                | MouseKind::ScrollRight
                        );
                        if is_scroll {
                            let dt = Instant::now().duration_since(last_scroll_at);
                            last_scroll_at = Instant::now();
                            if dt < Duration::from_millis(65) {
                                scroll_streak = (scroll_streak + 1).min(12);
                            } else {
                                scroll_streak = 0;
                            }
                            // Gentle velocity acceleration for rapid trackpad/touch swipes
                            let repeats = if scroll_streak >= 6 { 2 } else { 1 };
                            for _ in 0..repeats {
                                backend.inject_mouse(rx, ry, kind, mods);
                            }
                        } else {
                            backend.inject_mouse(rx, ry, kind, mods);
                        }
                        dirty = true;
                        active_until = Instant::now() + active_anim_window;
                    }
                    TermEvent::Key { code, mods, kind } => {
                        if input_paused {
                            continue;
                        }
                        backend.inject_key(code, mods, kind);
                        dirty = true;
                        active_until = Instant::now() + active_anim_window;
                    }
                    TermEvent::Paste(text) => {
                        if input_paused {
                            continue;
                        }
                        backend.inject_text(&text);
                        dirty = true;
                        active_until = Instant::now() + active_anim_window;
                    }
                }
            }
            backend.end_input_batch();
            if STOP_REQUESTED.load(Ordering::Relaxed) {
                break;
            }
        }

        // 3. Poll Agent IPC commands
        if let Some(ref srv) = pane_server {
            while let Some((req, stream)) = srv.poll_request() {
                let resp = handle_agent_request(req, backend.as_mut(), &mut dirty);
                if dirty {
                    active_until = Instant::now() + active_anim_window;
                }
                PaneServer::reply(stream, resp);
            }
        }

        // 4. Poll backend WM / XDamage / ScreenCaptureKit events
        if backend.poll_events() {
            dirty = true;
            active_until = Instant::now() + Duration::from_millis(120);
        }

        if !backend.is_alive() {
            app_log!("app exited; shutting down pane");
            break;
        }

        // 5. Sub-millisecond paced capture -> non-blocking submit to FramePump!
        let now = Instant::now();
        let in_active_window = now < active_until;
        let heartbeat_due = now.duration_since(last_heartbeat) >= heartbeat_interval;
        let want_frame = dirty || in_active_window || heartbeat_due;

        if want_frame && now >= next_frame_at {
            dirty = false;
            if heartbeat_due {
                last_heartbeat = now;
            }
            // Advance frame pacing clock cleanly without drift
            let next = next_frame_at + frame_interval;
            next_frame_at = if next < now { now + frame_interval } else { next };

            match backend.capture_bgra(&mut capture_buf) {
                Ok(Some((w, h))) => {
                    capture_buf = pump.submit(capture_buf, w, h);
                }
                Ok(None) => {}
                Err(e) => {
                    debug_log!("capture error: {e}");
                }
            }
        }

        // 6. Periodic debug stats & live GUI window title sync to Rex tab / OSC 7501
        if now.duration_since(last_title_poll) >= Duration::from_secs(1) {
            last_title_poll = now;
            if let Some(wt) = backend.window_title() {
                if wt != last_win_title {
                    last_win_title = wt.clone();
                    tty.set_window_title(&wt);
                    tty.set_program_status(&app_slug, "idle", Some(&wt));
                }
            }
        }

        if now.duration_since(last_stats) >= Duration::from_secs(5) {
            last_stats = now;
            let (s, dropped) = pump.stats();
            let avg = s.total_render_ms / (s.frames_seen.max(1) as f64);
            debug_log!(
                "stats transport={:?} seen={} drawn={} (full={} strip={} tile={}) drop={} bytes={} avg={:.2}ms",
                transport,
                s.frames_seen,
                s.frames_drawn,
                s.full_frames,
                s.strip_frames,
                s.tile_frames,
                dropped,
                s.bytes_sent,
                avg
            );
        }

        // 7. Multiplexed event wait (wakes in <0.05ms on stdin, XDamage, or IPC!)
        let wait_ms = if dirty || Instant::now() < active_until {
            let rem = next_frame_at.saturating_duration_since(Instant::now());
            // Cap wait cleanly at millisecond precision (0ms if frame already due)
            let ms = rem.as_millis().min(16) as i32;
            if ms == 0 && rem > Duration::from_micros(250) {
                1
            } else {
                ms
            }
        } else {
            let rem = heartbeat_interval.saturating_sub(Instant::now().duration_since(last_heartbeat));
            rem.as_millis().clamp(1, 100) as i32
        };

        let mut pfds = [
            libc::pollfd {
                fd: wake_pipe.read_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: backend_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: ipc_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds = if ipc_fd.is_some() {
            3
        } else if backend_fd.is_some() {
            2
        } else {
            1
        };
        unsafe {
            libc::poll(pfds.as_mut_ptr(), nfds, wait_ms);
        }
    }

    STOP_REQUESTED.store(true, Ordering::SeqCst);
    pump.stop();
    backend.shutdown();
    tty.clear_program_status();
    tty.leave_ui(kitty_kbd);
    tty.restore_raw();
    Ok(())
}

fn normalize_app_slug(name: &str) -> String {
    let low = name.trim().to_lowercase();
    match low.as_str() {
        "google chrome" | "chrome" | "chromium" | "chromium-browser" | "google-chrome" => {
            "chrome".into()
        }
        "visual studio code" | "code" | "vscode" => "vscode".into(),
        "firefox" | "mozilla firefox" => "firefox".into(),
        "safari" => "safari".into(),
        "calculator" | "gnome-calculator" => "calculator".into(),
        _ => {
            let s: String = low
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-') {
                        c
                    } else {
                        '-'
                    }
                })
                .take(32)
                .collect();
            let trimmed = s.trim_matches('-');
            if trimmed.is_empty() {
                "terminal-app".into()
            } else {
                trimmed.to_string()
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn set_process_comm(slug: &str) {
    // Linux PR_SET_NAME truncates to 15 bytes + NUL; updates /proc/<pid>/comm for Rex process icon matching
    let short: String = slug.chars().take(15).collect();
    if let Ok(c) = std::ffi::CString::new(short) {
        unsafe {
            libc::prctl(libc::PR_SET_NAME, c.as_ptr() as libc::c_ulong, 0, 0, 0);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn set_process_comm(_slug: &str) {}

fn handle_agent_request(
    req: AgentRequest,
    backend: &mut dyn backend::DisplayBackend,
    dirty: &mut bool,
) -> AgentResponse {
    match req {
        AgentRequest::Screenshot { path } => {
            let mut bgra = Vec::new();
            match backend.capture_bgra(&mut bgra) {
                Ok(Some((w, h))) if w > 0 && h > 0 && bgra.len() >= w * h * 4 => {
                    let mut rgba = vec![0u8; w * h * 4];
                    unsafe {
                        simd::swizzle_bgra_to_rgba_opaque_ptr(
                            bgra.as_ptr(),
                            w * 4,
                            rgba.as_mut_ptr(),
                            w * 4,
                            w,
                            h,
                        );
                    }
                    match agent::write_rgba_png(&path, &rgba, w as u32, h as u32) {
                        Ok(()) => AgentResponse {
                            ok: true,
                            message: Some(path),
                            width: Some(w as u32),
                            height: Some(h as u32),
                        },
                        Err(e) => AgentResponse {
                            ok: false,
                            message: Some(e),
                            width: None,
                            height: None,
                        },
                    }
                }
                _ => AgentResponse {
                    ok: false,
                    message: Some("no frame captured yet".into()),
                    width: None,
                    height: None,
                },
            }
        }
        AgentRequest::Tap { x, y, button } => {
            let btn = match button.to_lowercase().as_str() {
                "right" => MouseButton::Right,
                "middle" => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            backend.inject_mouse(x, y, MouseKind::Press(btn), Modifiers::default());
            thread::sleep(Duration::from_millis(20));
            backend.inject_mouse(x, y, MouseKind::Release(btn), Modifiers::default());
            *dirty = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Move { x, y } => {
            backend.inject_mouse(x, y, MouseKind::Move, Modifiers::default());
            *dirty = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Type { text } => {
            backend.inject_text(&text);
            *dirty = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Key { spec } => match agent::parse_key_spec(&spec) {
            Ok((code, mods)) => {
                backend.inject_key(code, mods, KeyEventKind::Tap);
                *dirty = true;
                AgentResponse {
                    ok: true,
                    message: None,
                    width: None,
                    height: None,
                }
            }
            Err(e) => AgentResponse {
                ok: false,
                message: Some(e),
                width: None,
                height: None,
            },
        },
        AgentRequest::Scroll {
            direction,
            steps,
            x,
            y,
        } => {
            let info = backend.info();
            let px = x.unwrap_or((info.width / 2) as i32);
            let py = y.unwrap_or((info.height / 2) as i32);
            let kind = match direction.to_lowercase().as_str() {
                "up" => MouseKind::ScrollUp,
                "left" => MouseKind::ScrollLeft,
                "right" => MouseKind::ScrollRight,
                _ => MouseKind::ScrollDown,
            };
            backend.begin_input_batch();
            for _ in 0..steps.clamp(1, 50) {
                backend.inject_mouse(px, py, kind, Modifiers::default());
            }
            backend.end_input_batch();
            *dirty = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Close => {
            STOP_REQUESTED.store(true, Ordering::SeqCst);
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
    }
}
