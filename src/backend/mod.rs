use std::os::unix::io::RawFd;

use crate::input::{KeyCode, KeyEventKind, Modifiers, MouseKind};

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct LaunchConfig {
    pub app: String,
    pub app_args: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub dpr: f32,
    pub fps: u32,
    pub app_mode: bool,
    pub mobile_ua: bool,
    pub window_title: Option<String>,
    pub keep_running: bool,
    pub no_virtual_display: bool,
    pub display_override: Option<String>,
    pub profile_dir: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AppInfo {
    pub name: String,
    pub command: String,
    pub running: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WindowSnapshot {
    pub app_name: String,
    pub app_pid: u32,
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub dpr: f32,
    pub display: String,
}

pub trait DisplayBackend {
    fn info(&self) -> WindowSnapshot;
    /// Current human-readable title of the active GUI window (e.g. active Chrome tab title).
    fn window_title(&self) -> Option<String> {
        None
    }
    /// Optional OS file descriptor that becomes readable when display/damage events arrive
    /// (e.g. X11 socket fd on Linux for instant 0ms XDamage wakeup).
    fn poll_fd(&self) -> Option<RawFd> {
        None
    }
    /// Processes pending display/WM events; returns true if new frame damage occurred.
    fn poll_events(&mut self) -> bool;
    /// Captures the current pane viewport as native BGRA/BGRX8888 into `out_bgra` (`w * h * 4`).
    /// Returns `Ok(Some((w, h)))` on success, `Ok(None)` if not ready yet.
    fn capture_bgra(&mut self, out_bgra: &mut Vec<u8>) -> Result<Option<(usize, usize)>, String>;
    /// Resizes the virtual window / viewport to `(width, height)` pixels.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), String>;
    /// Hints that a batch of input events is starting (defers flush until `end_input_batch`).
    fn begin_input_batch(&mut self) {}
    /// Flushes any batched input events to the display server.
    fn end_input_batch(&mut self) {}
    /// Injects a mouse event at pane-local pixel coordinates `(x, y)`.
    fn inject_mouse(&mut self, x: i32, y: i32, kind: MouseKind, mods: Modifiers);
    /// Injects a keyboard event.
    fn inject_key(&mut self, code: KeyCode, mods: Modifiers, kind: KeyEventKind);
    /// Types a string of text into the focused window.
    fn inject_text(&mut self, text: &str);
    /// Returns false once the app and its windows have exited.
    fn is_alive(&mut self) -> bool;
    /// Cleanly closes the app / window and tears down the virtual display.
    fn shutdown(&mut self);
}

pub fn launch_backend(cfg: LaunchConfig) -> Result<Box<dyn DisplayBackend>, String> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxBackend::launch(cfg)?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacosBackend::launch(cfg)?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = cfg;
        Err("terminal-app is only supported on Linux and macOS".into())
    }
}

pub fn list_apps() -> Vec<AppInfo> {
    #[cfg(target_os = "linux")]
    {
        linux::list_apps()
    }
    #[cfg(target_os = "macos")]
    {
        macos::list_apps()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Vec::new()
    }
}
