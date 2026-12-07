//! Native macOS backend powered by `macos/bridge.m`
//! (CGVirtualDisplay + ScreenCaptureKit + AXUIElement + CGEventPostToPid).

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};

use crate::backend::{AppInfo, DisplayBackend, LaunchConfig, WindowSnapshot};
use crate::input::{KeyCode, KeyEventKind, Modifiers, MouseButton, MouseKind};

#[repr(C)]
struct TappMacSession {
    _private: [u8; 0],
}

#[repr(C)]
struct TappMacLaunchOpts {
    app_name: *const c_char,
    app_args: *const *const c_char,
    app_args_len: usize,
    window_title: *const c_char,
    width_px: u32,
    height_px: u32,
    scale: u32,
    fps: u32,
    keep_running: bool,
    no_virtual_display: bool,
    app_mode: bool,
}

#[repr(C)]
struct TappMacInfo {
    app_pid: u32,
    window_id: u64,
    width_px: u32,
    height_px: u32,
    scale: u32,
    app_name: [c_char; 256],
    display_name: [c_char; 128],
}

extern "C" {
    fn tapp_mac_launch(
        opts: *const TappMacLaunchOpts,
        err_buf: *mut c_char,
        err_len: usize,
    ) -> *mut TappMacSession;
    fn tapp_mac_get_info(s: *mut TappMacSession, out_info: *mut TappMacInfo);
    fn tapp_mac_get_window_title(s: *mut TappMacSession, buf: *mut c_char, len: usize) -> bool;
    fn tapp_mac_poll_dirty(s: *mut TappMacSession) -> bool;
    fn tapp_mac_copy_frame(
        s: *mut TappMacSession,
        out_buf: *mut u8,
        cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i64;
    fn tapp_mac_resize(s: *mut TappMacSession, width_px: u32, height_px: u32) -> bool;
    fn tapp_mac_inject_mouse(
        s: *mut TappMacSession,
        x_px: i32,
        y_px: i32,
        kind: i32,
        button: i32,
        scroll_dx: i32,
        scroll_dy: i32,
    );
    fn tapp_mac_inject_key(
        s: *mut TappMacSession,
        vk: u16,
        unicode_cp: u32,
        mods: u32,
        kind: i32,
    );
    fn tapp_mac_inject_text(s: *mut TappMacSession, utf8_text: *const c_char);
    fn tapp_mac_is_alive(s: *mut TappMacSession) -> bool;
    fn tapp_mac_shutdown(s: *mut TappMacSession);
    fn tapp_mac_list_apps_json() -> *mut c_char;
    fn tapp_mac_check_permissions(prompt: bool) -> u32;
}

pub fn check_permissions(prompt: bool) -> (bool, bool) {
    let mask = unsafe { tapp_mac_check_permissions(prompt) };
    ((mask & 1) != 0, (mask & 2) != 0)
}

pub fn list_apps() -> Vec<AppInfo> {
    let ptr = unsafe { tapp_mac_list_apps_json() };
    if ptr.is_null() {
        return Vec::new();
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    unsafe { libc::free(ptr as *mut c_void) };
    serde_json::from_str(&s).unwrap_or_default()
}

pub struct MacosBackend {
    ptr: *mut TappMacSession,
}

impl MacosBackend {
    pub fn launch(cfg: LaunchConfig) -> Result<Self, String> {
        let c_app = CString::new(cfg.app.as_str()).map_err(|_| "invalid app name")?;
        let c_args: Vec<CString> = cfg
            .app_args
            .iter()
            .filter_map(|a| CString::new(a.as_str()).ok())
            .collect();
        let c_arg_ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        let c_title = cfg
            .window_title
            .as_deref()
            .and_then(|t| CString::new(t).ok());

        let opts = TappMacLaunchOpts {
            app_name: c_app.as_ptr(),
            app_args: c_arg_ptrs.as_ptr(),
            app_args_len: c_arg_ptrs.len(),
            window_title: c_title.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
            width_px: cfg.width.max(64),
            height_px: cfg.height.max(64),
            scale: (cfg.dpr.round() as u32).max(1),
            fps: cfg.fps.max(1),
            keep_running: cfg.keep_running,
            no_virtual_display: cfg.no_virtual_display,
            app_mode: cfg.app_mode,
        };

        let mut err_buf = [0 as c_char; 512];
        let ptr = unsafe { tapp_mac_launch(&opts, err_buf.as_mut_ptr(), err_buf.len()) };
        if ptr.is_null() {
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(msg);
        }
        Ok(Self { ptr })
    }
}

impl DisplayBackend for MacosBackend {
    fn info(&self) -> WindowSnapshot {
        let mut raw: TappMacInfo = unsafe { std::mem::zeroed() };
        unsafe { tapp_mac_get_info(self.ptr, &mut raw) };
        let app_name = unsafe { CStr::from_ptr(raw.app_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let display = unsafe { CStr::from_ptr(raw.display_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let scale = raw.scale.max(1) as f32;
        WindowSnapshot {
            app_name,
            app_pid: raw.app_pid,
            window_id: raw.window_id,
            width: raw.width_px,
            height: raw.height_px,
            logical_width: ((raw.width_px as f32) / scale).round().max(1.0) as u32,
            logical_height: ((raw.height_px as f32) / scale).round().max(1.0) as u32,
            dpr: scale,
            display,
        }
    }

    fn window_title(&self) -> Option<String> {
        let mut buf = [0 as c_char; 512];
        if unsafe { tapp_mac_get_window_title(self.ptr, buf.as_mut_ptr(), buf.len()) } {
            let s = unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }

    fn poll_events(&mut self) -> bool {
        unsafe { tapp_mac_poll_dirty(self.ptr) }
    }

    fn capture_bgra(&mut self, out_bgra: &mut Vec<u8>) -> Result<Option<(usize, usize)>, String> {
        let mut w = 0u32;
        let mut h = 0u32;
        let mut n = unsafe {
            tapp_mac_copy_frame(self.ptr, out_bgra.as_mut_ptr(), out_bgra.len(), &mut w, &mut h)
        };
        if n < 0 {
            let needed = (-n) as usize;
            out_bgra.resize(needed, 0);
            n = unsafe {
                tapp_mac_copy_frame(self.ptr, out_bgra.as_mut_ptr(), out_bgra.len(), &mut w, &mut h)
            };
        }
        if n > 0 && w > 0 && h > 0 {
            out_bgra.truncate(n as usize);
            Ok(Some((w as usize, h as usize)))
        } else {
            Ok(None)
        }
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        unsafe {
            tapp_mac_resize(self.ptr, width, height);
        }
        Ok(())
    }

    fn inject_mouse(&mut self, x: i32, y: i32, kind: MouseKind, _mods: Modifiers) {
        let (k, btn, sdx, sdy) = match kind {
            MouseKind::Move => (0, 0, 0, 0),
            MouseKind::Press(b) => (1, mac_btn(b), 0, 0),
            MouseKind::Release(b) => (2, mac_btn(b), 0, 0),
            MouseKind::ScrollUp => (3, 0, 0, 3),
            MouseKind::ScrollDown => (3, 0, 0, -3),
            MouseKind::ScrollLeft => (3, 0, 3, 0),
            MouseKind::ScrollRight => (3, 0, -3, 0),
        };
        unsafe { tapp_mac_inject_mouse(self.ptr, x, y, k, btn, sdx, sdy) };
    }

    fn inject_key(&mut self, code: KeyCode, mods: Modifiers, kind: KeyEventKind) {
        let (vk, cp) = mac_keycode(code);
        let mut m = 0u32;
        if mods.shift {
            m |= 1;
        }
        if mods.alt {
            m |= 2;
        }
        if mods.ctrl {
            m |= 4;
        }
        if mods.super_key {
            m |= 8;
        }
        let k = match kind {
            KeyEventKind::Tap => 0,
            KeyEventKind::Press | KeyEventKind::Repeat => 1,
            KeyEventKind::Release => 2,
        };
        unsafe { tapp_mac_inject_key(self.ptr, vk, cp, m, k) };
    }

    fn inject_text(&mut self, text: &str) {
        if let Ok(c) = CString::new(text) {
            unsafe { tapp_mac_inject_text(self.ptr, c.as_ptr()) };
        }
    }

    fn is_alive(&mut self) -> bool {
        unsafe { tapp_mac_is_alive(self.ptr) }
    }

    fn shutdown(&mut self) {
        if !self.ptr.is_null() {
            unsafe { tapp_mac_shutdown(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl Drop for MacosBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn mac_btn(b: MouseButton) -> i32 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::Back | MouseButton::Forward => 1,
    }
}

fn mac_keycode(code: KeyCode) -> (u16, u32) {
    match code {
        KeyCode::Enter => (36, 0),
        KeyCode::Tab => (48, 0),
        KeyCode::Backspace => (51, 0),
        KeyCode::Escape => (53, 0),
        KeyCode::Left => (123, 0),
        KeyCode::Right => (124, 0),
        KeyCode::Down => (125, 0),
        KeyCode::Up => (126, 0),
        KeyCode::Home => (115, 0),
        KeyCode::End => (119, 0),
        KeyCode::PageUp => (116, 0),
        KeyCode::PageDown => (121, 0),
        KeyCode::Delete => (117, 0),
        KeyCode::Insert => (114, 0),
        KeyCode::F(1) => (122, 0),
        KeyCode::F(2) => (120, 0),
        KeyCode::F(3) => (99, 0),
        KeyCode::F(4) => (118, 0),
        KeyCode::F(5) => (96, 0),
        KeyCode::F(6) => (97, 0),
        KeyCode::F(7) => (98, 0),
        KeyCode::F(8) => (100, 0),
        KeyCode::F(9) => (101, 0),
        KeyCode::F(10) => (109, 0),
        KeyCode::F(11) => (103, 0),
        KeyCode::F(12) => (111, 0),
        KeyCode::F(_) => (0, 0),
        KeyCode::Char(ch) => {
            let vk = match ch.to_ascii_lowercase() {
                'a' => 0, 's' => 1, 'd' => 2, 'f' => 3, 'h' => 4, 'g' => 5,
                'z' => 6, 'x' => 7, 'c' => 8, 'v' => 9, 'b' => 11, 'q' => 12,
                'w' => 13, 'e' => 14, 'r' => 15, 'y' => 16, 't' => 17,
                '1' => 18, '2' => 19, '3' => 20, '4' => 21, '6' => 22, '5' => 23,
                '=' => 24, '9' => 25, '7' => 26, '-' => 27, '8' => 28, '0' => 29,
                ']' => 30, 'o' => 31, 'u' => 32, '[' => 33, 'i' => 34, 'p' => 35,
                'l' => 37, 'j' => 38, '\'' => 39, 'k' => 40, ';' => 41, '\\' => 42,
                ',' => 43, '/' => 44, 'n' => 45, 'm' => 46, '.' => 47, ' ' => 49,
                '`' => 50,
                _ => 0,
            };
            (vk, ch as u32)
        }
    }
}
