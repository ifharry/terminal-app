//! Main interactive session loop connecting:
//! - Terminal TTY (raw mode, Kitty graphics, mouse/keyboard input, SIGWINCH)
//! - Adaptive Viewport / Auto-DPR (`src/viewport.rs`: iPhone mobile 3x, MacBook 2x, 1x desktop)
//! - Platform `DisplayBackend` (Linux Xvfb/X11 or macOS CGVirtualDisplay/ScreenCaptureKit)
//! - Agent Unix-socket IPC server (`screenshot`, `tap`, `type`, `key`, `scroll`, `close`)

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::agent::{self, AgentRequest, AgentResponse, PaneMeta, PaneServer};
use crate::backend::{self, LaunchConfig};
use crate::input::{InputParser, KeyEventKind, Modifiers, MouseButton, MouseKind, TermEvent};
use crate::kitty::KittyRenderer;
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

pub fn run(opts: SessionOptions) -> Result<(), String> {
    let tty = Tty::new();
    if !tty.is_tty() {
        return Err("run `terminal-app open` inside an interactive terminal pane (Rex, Ghostty, or kitty)".into());
    }

    tty.enter_raw()
        .map_err(|e| format!("failed to enter raw terminal mode: {e}"))?;
    install_signal_handlers();

    // Probe terminal capabilities before entering UI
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
        "\x1b[H Launching {} ({}x{} CSS @ {:.1}x, {:?})  ·  ctrl+q: close  ·  ctrl+esc: pause input",
        opts.app, vp.logical_w, vp.logical_h, vp.target_dpr, transport
    ));

    let launch_cfg = LaunchConfig {
        app: opts.app.clone(),
        app_args: opts.app_args.clone(),
        width: vp.render_w as u32,
        height: vp.render_h as u32,
        dpr: launch_dpr,
        fps: opts.fps.clamp(1, 120),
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
    app_log!(
        "session started app=\"{}\" pid={} display={} pane={}x{} render={}x{} logical={}x{} launch_dpr={:.1} target_dpr={:.1} client={}:{} ({:?}) transport={:?} kitty_kbd={}",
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

    let mut renderer = KittyRenderer::new(transport);
    renderer.reset(
        &tty,
        vp.render_cell_w,
        vp.render_cell_h,
        vp.render_w,
        vp.render_h,
        vp.cols,
        vp.rows,
        vp.use_cell_fit,
    );

    let mut parser = InputParser::new();
    let mut stdin_buf = [0u8; 4096];
    let mut rgba_buf: Vec<u8> = Vec::with_capacity(vp.render_w * vp.render_h * 4);
    let mut last_frame_dims: (usize, usize) = (0, 0);

    let frame_interval = Duration::from_micros(1_000_000 / (opts.fps.clamp(1, 120) as u64));
    let heartbeat_interval = Duration::from_millis(250);
    let client_poll_interval = Duration::from_secs(2);
    let mut last_render = Instant::now() - frame_interval;
    let mut last_client_poll = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_size = size;
    let mut last_client = client_hint;
    let mut input_paused = false;
    let mut force_capture = true;

    while !STOP_REQUESTED.load(Ordering::Relaxed) {
        // 1. Handle terminal resize (SIGWINCH, missed early resize, or Rex client switch iPhone <-> MacBook)
        let winch = WINCH_RECEIVED.swap(false, Ordering::SeqCst);
        let check_size = winch || last_render.elapsed() >= heartbeat_interval;
        if check_size {
            let new_size = tty.size();
            let size_changed = new_size != last_size;
            let client_changed = if size_changed || last_client_poll.elapsed() >= client_poll_interval {
                last_client_poll = Instant::now();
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
                    renderer.reset(
                        &tty,
                        vp.render_cell_w,
                        vp.render_cell_h,
                        vp.render_w,
                        vp.render_h,
                        vp.cols,
                        vp.rows,
                        vp.use_cell_fit,
                    );
                    if let Some(ref srv) = pane_server {
                        srv.update_viewport(
                            vp.render_w as u32,
                            vp.render_h as u32,
                            vp.logical_w,
                            vp.logical_h,
                            vp.target_dpr,
                        );
                    }
                    force_capture = true;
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

        // 2. Poll terminal stdin (short 8ms timeout)
        match tty.read_stdin(&mut stdin_buf, 8) {
            Ok(n) if n > 0 => {
                let events = parser.feed(&stdin_buf[..n]);
                for ev in events {
                    match ev {
                        TermEvent::Quit => {
                            STOP_REQUESTED.store(true, Ordering::SeqCst);
                            break;
                        }
                        TermEvent::TogglePassthrough => {
                            input_paused = !input_paused;
                            debug_log!("input passthrough paused={input_paused}");
                        }
                        TermEvent::Focus(_focused) => {}
                        TermEvent::Mouse { x, y, kind, mods } => {
                            if input_paused {
                                continue;
                            }
                            if opts.no_hover && kind == MouseKind::Move {
                                continue;
                            }
                            let (rx, ry) = vp.map_terminal_to_render(x, y);
                            backend.inject_mouse(rx, ry, kind, mods);
                            force_capture = true;
                        }
                        TermEvent::Key { code, mods, kind } => {
                            if input_paused {
                                continue;
                            }
                            backend.inject_key(code, mods, kind);
                            force_capture = true;
                        }
                        TermEvent::Paste(text) => {
                            if input_paused {
                                continue;
                            }
                            backend.inject_text(&text);
                            force_capture = true;
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(_) => {
                break;
            }
        }

        // 3. Poll Agent IPC socket commands
        if let Some(ref srv) = pane_server {
            while let Some((req, stream)) = srv.poll_request() {
                let resp = handle_agent_request(
                    req,
                    backend.as_mut(),
                    &mut rgba_buf,
                    &mut last_frame_dims,
                    &mut force_capture,
                );
                PaneServer::reply(stream, resp);
            }
        }

        // 4. Poll backend WM / damage events
        let had_damage = backend.poll_events();
        if had_damage {
            force_capture = true;
        }

        if !backend.is_alive() {
            app_log!("app exited; shutting down pane");
            break;
        }

        // 5. Capture & render at target FPS when damaged or on heartbeat
        let elapsed = last_render.elapsed();
        let should_capture =
            (force_capture && elapsed >= frame_interval) || elapsed >= heartbeat_interval;

        if should_capture {
            force_capture = false;
            last_render = Instant::now();
            match backend.capture_rgba(&mut rgba_buf) {
                Ok(Some((w, h))) => {
                    last_frame_dims = (w, h);
                    renderer.render_rgba(&tty, &rgba_buf, w, h);
                }
                Ok(None) => {}
                Err(e) => {
                    debug_log!("capture error: {e}");
                }
            }
        }

        // 6. Periodic debug stats
        if last_stats.elapsed() >= Duration::from_secs(5) {
            last_stats = Instant::now();
            let s = &renderer.stats;
            let avg = s.total_render_ms / (s.frames_seen.max(1) as f64);
            debug_log!(
                "stats transport={:?} seen={} drawn={} (full={} tile={}) bytes={} avg={:.2}ms",
                renderer.transport(),
                s.frames_seen,
                s.frames_drawn,
                s.full_frames,
                s.tile_frames,
                s.bytes_sent,
                avg
            );
        }
    }

    backend.shutdown();
    tty.leave_ui(kitty_kbd);
    tty.restore_raw();
    Ok(())
}

fn handle_agent_request(
    req: AgentRequest,
    backend: &mut dyn backend::DisplayBackend,
    rgba_buf: &mut Vec<u8>,
    last_dims: &mut (usize, usize),
    force_capture: &mut bool,
) -> AgentResponse {
    match req {
        AgentRequest::Screenshot { path } => {
            if let Ok(Some((w, h))) = backend.capture_rgba(rgba_buf) {
                *last_dims = (w, h);
            }
            let (w, h) = *last_dims;
            if w == 0 || h == 0 || rgba_buf.len() < w * h * 4 {
                return AgentResponse {
                    ok: false,
                    message: Some("no frame captured yet".into()),
                    width: None,
                    height: None,
                };
            }
            match agent::write_rgba_png(&path, &rgba_buf[..w * h * 4], w as u32, h as u32) {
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
        AgentRequest::Tap { x, y, button } => {
            let btn = match button.to_lowercase().as_str() {
                "right" => MouseButton::Right,
                "middle" => MouseButton::Middle,
                _ => MouseButton::Left,
            };
            backend.inject_mouse(x, y, MouseKind::Press(btn), Modifiers::default());
            std::thread::sleep(Duration::from_millis(20));
            backend.inject_mouse(x, y, MouseKind::Release(btn), Modifiers::default());
            *force_capture = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Move { x, y } => {
            backend.inject_mouse(x, y, MouseKind::Move, Modifiers::default());
            *force_capture = true;
            AgentResponse {
                ok: true,
                message: None,
                width: None,
                height: None,
            }
        }
        AgentRequest::Type { text } => {
            backend.inject_text(&text);
            *force_capture = true;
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
                *force_capture = true;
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
            for _ in 0..steps.clamp(1, 50) {
                backend.inject_mouse(px, py, kind, Modifiers::default());
            }
            *force_capture = true;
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
