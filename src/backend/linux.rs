//! Pure-Rust headless Linux backend using private `Xvfb` + `x11rb`:
//! - Spawns a private `Xvfb` display via `-displayfd` (zero race conditions)
//! - Built-in lightweight EWMH X11 Window Manager (auto-fits windows to pane, handles dialogs)
//! - MIT-SHM zero-socket-copy pixel capture + XDamage event-driven updates
//! - XTEST mouse & keyboard injection (including dynamic Unicode keysym mapping)
//! - Smart browser & app launcher (Chrome, Chrome-for-Testing, Chromium, Firefox, .desktop, URLs)

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::damage::{self, ConnectionExt as DamageExt};
use x11rb::protocol::shm::ConnectionExt as ShmExt;
use x11rb::protocol::xproto::{self, AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, EventMask, ImageFormat, InputFocus, PropMode, StackMode, Window, WindowClass};
use x11rb::protocol::xtest::ConnectionExt as XTestExt;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::backend::{AppInfo, DisplayBackend, LaunchConfig, WindowSnapshot};
use crate::browser;
use crate::input::{KeyCode, KeyEventKind, Modifiers, MouseButton, MouseKind};
use crate::{app_log, debug_log};

const CANVAS_MIN_W: u32 = 4096;
const CANVAS_MIN_H: u32 = 4096;

struct Atoms {
    wm_protocols: u32,
    wm_delete_window: u32,
    wm_transient_for: u32,
    net_supported: u32,
    net_supporting_wm_check: u32,
    net_wm_name: u32,
    utf8_string: u32,
    net_active_window: u32,
    net_workarea: u32,
    net_client_list: u32,
    net_wm_state: u32,
    net_wm_state_max_h: u32,
    net_wm_state_max_v: u32,
    net_wm_state_fullscreen: u32,
    net_wm_window_type: u32,
    net_wm_window_type_dialog: u32,
    net_wm_window_type_popup_menu: u32,
    net_wm_window_type_dropdown_menu: u32,
    net_wm_window_type_tooltip: u32,
    net_wm_window_type_combo: u32,
    net_wm_window_type_utility: u32,
    net_close_window: u32,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let get = |name: &[u8]| -> Result<u32, String> {
            conn.intern_atom(false, name)
                .map_err(|e| format!("intern_atom failed: {e}"))?
                .reply()
                .map_err(|e| format!("intern_atom reply failed: {e}"))
                .map(|r| r.atom)
        };
        Ok(Self {
            wm_protocols: get(b"WM_PROTOCOLS")?,
            wm_delete_window: get(b"WM_DELETE_WINDOW")?,
            wm_transient_for: AtomEnum::WM_TRANSIENT_FOR.into(),
            net_supported: get(b"_NET_SUPPORTED")?,
            net_supporting_wm_check: get(b"_NET_SUPPORTING_WM_CHECK")?,
            net_wm_name: get(b"_NET_WM_NAME")?,
            utf8_string: get(b"UTF8_STRING")?,
            net_active_window: get(b"_NET_ACTIVE_WINDOW")?,
            net_workarea: get(b"_NET_WORKAREA")?,
            net_client_list: get(b"_NET_CLIENT_LIST")?,
            net_wm_state: get(b"_NET_WM_STATE")?,
            net_wm_state_max_h: get(b"_NET_WM_STATE_MAXIMIZED_HORZ")?,
            net_wm_state_max_v: get(b"_NET_WM_STATE_MAXIMIZED_VERT")?,
            net_wm_state_fullscreen: get(b"_NET_WM_STATE_FULLSCREEN")?,
            net_wm_window_type: get(b"_NET_WM_WINDOW_TYPE")?,
            net_wm_window_type_dialog: get(b"_NET_WM_WINDOW_TYPE_DIALOG")?,
            net_wm_window_type_popup_menu: get(b"_NET_WM_WINDOW_TYPE_POPUP_MENU")?,
            net_wm_window_type_dropdown_menu: get(b"_NET_WM_WINDOW_TYPE_DROPDOWN_MENU")?,
            net_wm_window_type_tooltip: get(b"_NET_WM_WINDOW_TYPE_TOOLTIP")?,
            net_wm_window_type_combo: get(b"_NET_WM_WINDOW_TYPE_COMBO")?,
            net_wm_window_type_utility: get(b"_NET_WM_WINDOW_TYPE_UTILITY")?,
            net_close_window: get(b"_NET_CLOSE_WINDOW")?,
        })
    }
}

struct ShmCapture {
    seg: u32,
    ptr: *mut u8,
    size: usize,
}

impl ShmCapture {
    fn create(conn: &RustConnection, max_w: u32, max_h: u32) -> Result<Self, String> {
        let size = (max_w as usize) * (max_h as usize) * 4;
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            return Err(format!("shmget({size}) failed: {}", std::io::Error::last_os_error()));
        }
        let ptr = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        if ptr == (-1isize) as *mut libc::c_void {
            unsafe {
                libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
            }
            return Err(format!("shmat failed: {}", std::io::Error::last_os_error()));
        }

        let seg = conn.generate_id().map_err(|e| format!("generate_id failed: {e}"))?;
        let attach_res = conn
            .shm_attach(seg, shmid as u32, false)
            .map_err(|e| format!("{e}"))
            .and_then(|c| c.check().map_err(|e| format!("{e}")));

        // Mark for automatic kernel removal as soon as both processes detach/exit.
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        }

        if let Err(e) = attach_res {
            unsafe {
                libc::shmdt(ptr);
            }
            return Err(format!("X11 MIT-SHM attach failed: {e}"));
        }

        Ok(Self {
            seg,
            ptr: ptr as *mut u8,
            size,
        })
    }

    fn detach(&mut self, conn: &RustConnection) {
        if !self.ptr.is_null() {
            let _ = conn.shm_detach(self.seg);
            let _ = conn.flush();
            unsafe {
                libc::shmdt(self.ptr as *const libc::c_void);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

impl Drop for ShmCapture {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                libc::shmdt(self.ptr as *const libc::c_void);
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct KeyMap {
    /// keysym -> (keycode, needs_shift)
    sym_to_code: HashMap<u32, (u8, bool)>,
    shift_code: u8,
    ctrl_code: u8,
    alt_code: u8,
    super_code: u8,
    spare_code: Option<u8>,
}

impl KeyMap {
    fn load(conn: &RustConnection) -> Result<Self, String> {
        let setup = conn.setup();
        let min_kc = setup.min_keycode;
        let max_kc = setup.max_keycode;
        let count = max_kc.saturating_sub(min_kc) + 1;
        let reply = conn
            .get_keyboard_mapping(min_kc, count)
            .map_err(|e| format!("get_keyboard_mapping: {e}"))?
            .reply()
            .map_err(|e| format!("get_keyboard_mapping reply: {e}"))?;

        let per = reply.keysyms_per_keycode as usize;
        let mut sym_to_code = HashMap::new();
        let mut spare_code = None;

        for idx in 0..count as usize {
            let kc = min_kc + idx as u8;
            let row = &reply.keysyms[idx * per..(idx + 1) * per];
            if row.iter().all(|&s| s == 0) && spare_code.is_none() && kc >= 8 {
                spare_code = Some(kc);
            }
            // Prefer unshifted (column 0), then shifted (column 1)
            if per >= 1 && row[0] != 0 {
                sym_to_code.entry(row[0]).or_insert((kc, false));
            }
            if per >= 2 && row[1] != 0 && row[1] != row[0] {
                sym_to_code.entry(row[1]).or_insert((kc, true));
            }
        }

        let shift_code = sym_to_code.get(&0xffe1).map(|&(c, _)| c).unwrap_or(50); // Shift_L
        let ctrl_code = sym_to_code.get(&0xffe3).map(|&(c, _)| c).unwrap_or(37); // Control_L
        let alt_code = sym_to_code.get(&0xffe9).map(|&(c, _)| c).unwrap_or(64); // Alt_L
        let super_code = sym_to_code.get(&0xffeb).map(|&(c, _)| c).unwrap_or(133); // Super_L

        Ok(Self {
            sym_to_code,
            shift_code,
            ctrl_code,
            alt_code,
            super_code,
            spare_code,
        })
    }
}

pub struct LinuxBackend {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    wm_check_win: Window,
    damage_id: Option<u32>,
    shm: Option<ShmCapture>,
    keymap: KeyMap,
    xvfb: Option<Child>,
    app_child: Option<Child>,
    temp_profile: Option<PathBuf>,
    display_name: String,
    app_name: String,
    app_pid: u32,
    keep_running: bool,
    owns_wm: bool,
    canvas_w: u32,
    canvas_h: u32,
    pane_w: u32,
    pane_h: u32,
    dpr: f32,
    managed_windows: Vec<Window>,
    transient_windows: HashSet<Window>,
    active_window: Option<Window>,
    launched_at: Instant,
    ever_had_window: bool,
    damaged: bool,
    batching_input: bool,
    shut_down: bool,
}

impl LinuxBackend {
    pub fn launch(cfg: LaunchConfig) -> Result<Self, String> {
        let pane_w = cfg.width.max(64);
        let pane_h = cfg.height.max(64);
        let canvas_w = pane_w.max(CANVAS_MIN_W);
        let canvas_h = pane_h.max(CANVAS_MIN_H);

        let (display_name, xvfb, owns_wm) = if let Some(ref disp) = cfg.display_override {
            (disp.clone(), None, false)
        } else {
            let (disp, child) = spawn_xvfb(canvas_w, canvas_h)?;
            (disp, Some(child), true)
        };

        app_log!(
            "linux backend connected display={display_name} pane={}x{} canvas={}x{}",
            pane_w,
            pane_h,
            canvas_w,
            canvas_h
        );

        let (conn, screen_num) = RustConnection::connect(Some(&display_name))
            .map_err(|e| format!("failed to connect to X11 display {display_name}: {e}"))?;
        let root = conn.setup().roots[screen_num].root;
        let atoms = Atoms::intern(&conn)?;

        // Create hidden WM check window & advertise EWMH support + HiDPI Xft.dpi
        let wm_check_win = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
        let dpr = cfg.dpr.clamp(0.5, 4.0);
        if owns_wm {
            setup_ewmh_wm(&conn, root, wm_check_win, &atoms, pane_w, pane_h)?;
            let dpi = (96.0 * dpr).round() as u32;
            let res_str = format!("Xft.dpi:\t{dpi}\nXft.antialias:\t1\nXft.hinting:\t1\n");
            let _ = conn.change_property8(
                PropMode::REPLACE,
                root,
                AtomEnum::RESOURCE_MANAGER,
                AtomEnum::STRING,
                res_str.as_bytes(),
            );
            let _ = conn.flush();
        }

        // Enable XDamage on root for event-driven low-CPU capture
        let damage_id = match conn.damage_query_version(1, 1).ok().and_then(|c| c.reply().ok()) {
            Some(_) => {
                let did = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
                if conn
                    .damage_create(did, root, damage::ReportLevel::NON_EMPTY)
                    .ok()
                    .and_then(|c| c.check().ok())
                    .is_some()
                {
                    Some(did)
                } else {
                    None
                }
            }
            None => None,
        };

        // Enable MIT-SHM capture buffer
        let shm = match conn.shm_query_version().ok().and_then(|c| c.reply().ok()) {
            Some(_) => match ShmCapture::create(&conn, canvas_w, canvas_h) {
                Ok(s) => Some(s),
                Err(e) => {
                    app_log!("MIT-SHM unavailable, falling back to GetImage: {e}");
                    None
                }
            },
            None => None,
        };

        let keymap = KeyMap::load(&conn)?;

        // Launch the requested app inside this private Xvfb display
        let (app_name, app_child, temp_profile) =
            spawn_linux_app(&cfg, &display_name, pane_w, pane_h)?;
        let app_pid = app_child.id();

        app_log!(
            "launched app=\"{app_name}\" pid={app_pid} shm={} damage={}",
            shm.is_some(),
            damage_id.is_some()
        );

        let mut backend = Self {
            conn,
            root,
            atoms,
            wm_check_win,
            damage_id,
            shm,
            keymap,
            xvfb,
            app_child: Some(app_child),
            temp_profile,
            display_name,
            app_name,
            app_pid,
            keep_running: cfg.keep_running,
            owns_wm,
            canvas_w,
            canvas_h,
            pane_w,
            pane_h,
            dpr,
            managed_windows: Vec::new(),
            transient_windows: HashSet::new(),
            active_window: None,
            launched_at: Instant::now(),
            ever_had_window: false,
            damaged: true,
            batching_input: false,
            shut_down: false,
        };

        // Drain initial events briefly so early windows get placed immediately
        backend.poll_events();
        Ok(backend)
    }

    fn is_transient_or_popup(&self, win: Window) -> bool {
        if let Ok(cookie) = self.conn.get_property(
            false,
            win,
            self.atoms.wm_transient_for,
            AtomEnum::WINDOW,
            0,
            1,
        ) {
            if let Ok(reply) = cookie.reply() {
                if reply.value_len > 0 {
                    return true;
                }
            }
        }
        if let Ok(cookie) = self.conn.get_property(
            false,
            win,
            self.atoms.net_wm_window_type,
            AtomEnum::ATOM,
            0,
            8,
        ) {
            if let Ok(reply) = cookie.reply() {
                if let Some(iter) = reply.value32() {
                    for atom in iter {
                        if atom == self.atoms.net_wm_window_type_dialog
                            || atom == self.atoms.net_wm_window_type_popup_menu
                            || atom == self.atoms.net_wm_window_type_dropdown_menu
                            || atom == self.atoms.net_wm_window_type_tooltip
                            || atom == self.atoms.net_wm_window_type_combo
                            || atom == self.atoms.net_wm_window_type_utility
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn fit_main_window(&self, win: Window) {
        let aux = ConfigureWindowAux::new()
            .x(0)
            .y(0)
            .width(self.pane_w)
            .height(self.pane_h)
            .border_width(0);
        let _ = self.conn.configure_window(win, &aux);
        let states = [
            self.atoms.net_wm_state_max_h,
            self.atoms.net_wm_state_max_v,
        ];
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.atoms.net_wm_state,
            AtomEnum::ATOM,
            &states,
        );
    }

    fn fit_transient_window(&self, win: Window) {
        if let Ok(cookie) = self.conn.get_geometry(win) {
            if let Ok(geom) = cookie.reply() {
                let w = (geom.width as u32).clamp(120, self.pane_w);
                let h = (geom.height as u32).clamp(80, self.pane_h);
                let x = ((self.pane_w.saturating_sub(w)) / 2) as i32;
                let y = ((self.pane_h.saturating_sub(h)) / 2) as i32;
                let aux = ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(w)
                    .height(h)
                    .border_width(0);
                let _ = self.conn.configure_window(win, &aux);
            }
        }
    }

    fn focus_window(&mut self, win: Window) {
        self.active_window = Some(win);
        let _ = self
            .conn
            .configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let _ = self.conn.set_input_focus(
            InputFocus::POINTER_ROOT,
            win,
            x11rb::CURRENT_TIME,
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_active_window,
            AtomEnum::WINDOW,
            &[win],
        );
    }

    fn update_client_list(&self) {
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_client_list,
            AtomEnum::WINDOW,
            &self.managed_windows,
        );
    }

    fn update_workarea(&self) {
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atoms.net_workarea,
            AtomEnum::CARDINAL,
            &[0, 0, self.pane_w, self.pane_h],
        );
    }

    fn handle_map_request(&mut self, win: Window) {
        if win == self.wm_check_win {
            return;
        }
        let transient = self.is_transient_or_popup(win);
        if transient {
            self.transient_windows.insert(win);
            self.fit_transient_window(win);
        } else {
            if !self.managed_windows.contains(&win) {
                self.managed_windows.push(win);
            }
            self.fit_main_window(win);
            self.update_client_list();
        }
        let _ = self.conn.map_window(win);
        self.focus_window(win);
        self.ever_had_window = true;
        self.damaged = true;
        let _ = self.conn.flush();
        debug_log!("WM mapped win={win} transient={transient} pane={}x{}", self.pane_w, self.pane_h);
    }

    fn handle_configure_request(&mut self, ev: xproto::ConfigureRequestEvent) {
        if self.managed_windows.contains(&ev.window) {
            self.fit_main_window(ev.window);
        } else if self.transient_windows.contains(&ev.window) {
            let w = (ev.width as u32).clamp(64, self.pane_w);
            let h = (ev.height as u32).clamp(48, self.pane_h);
            let x = (ev.x as i32).clamp(0, (self.pane_w.saturating_sub(w)) as i32);
            let y = (ev.y as i32).clamp(0, (self.pane_h.saturating_sub(h)) as i32);
            let aux = ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(w)
                .height(h)
                .border_width(0);
            let _ = self.conn.configure_window(ev.window, &aux);
        } else {
            // Pass through for override-redirect / unknown windows (popups, menus)
            let aux = ConfigureWindowAux::from_configure_request(&ev);
            let _ = self.conn.configure_window(ev.window, &aux);
        }
        self.damaged = true;
        let _ = self.conn.flush();
    }

    fn handle_window_removed(&mut self, win: Window) {
        self.transient_windows.remove(&win);
        if let Some(pos) = self.managed_windows.iter().position(|&w| w == win) {
            self.managed_windows.remove(pos);
            self.update_client_list();
            if self.active_window == Some(win) {
                if let Some(&next) = self.managed_windows.last() {
                    self.focus_window(next);
                } else {
                    self.active_window = None;
                }
            }
            self.damaged = true;
            let _ = self.conn.flush();
        }
    }

    fn send_keycode(&self, keycode: u8, press: bool) {
        let ev_type = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        let _ = self
            .conn
            .xtest_fake_input(ev_type, keycode, 0, self.root, 0, 0, 0);
    }

    fn send_keysym(&mut self, keysym: u32, mods: Modifiers, kind: KeyEventKind) {
        let mut temp_mapped = false;
        let (kc, sym_needs_shift) = if let Some(&pair) = self.keymap.sym_to_code.get(&keysym) {
            pair
        } else if let Some(spare) = self.keymap.spare_code {
            // Dynamically bind Unicode keysym to spare keycode
            let _ = self.conn.change_keyboard_mapping(1, spare, 1, &[keysym]);
            let _ = self.conn.sync();
            temp_mapped = true;
            (spare, false)
        } else {
            return;
        };

        let use_shift = mods.shift || sym_needs_shift;
        match kind {
            KeyEventKind::Press | KeyEventKind::Repeat => {
                if use_shift {
                    self.send_keycode(self.keymap.shift_code, true);
                }
                if mods.ctrl {
                    self.send_keycode(self.keymap.ctrl_code, true);
                }
                if mods.alt {
                    self.send_keycode(self.keymap.alt_code, true);
                }
                if mods.super_key {
                    self.send_keycode(self.keymap.super_code, true);
                }
                self.send_keycode(kc, true);
                if temp_mapped {
                    // Release immediately for dynamically mapped Unicode keys
                    self.send_keycode(kc, false);
                }
                if mods.super_key {
                    self.send_keycode(self.keymap.super_code, false);
                }
                if mods.alt {
                    self.send_keycode(self.keymap.alt_code, false);
                }
                if mods.ctrl {
                    self.send_keycode(self.keymap.ctrl_code, false);
                }
                if use_shift {
                    self.send_keycode(self.keymap.shift_code, false);
                }
            }
            KeyEventKind::Release => {
                if !temp_mapped {
                    self.send_keycode(kc, false);
                }
            }
            KeyEventKind::Tap => {
                if use_shift {
                    self.send_keycode(self.keymap.shift_code, true);
                }
                if mods.ctrl {
                    self.send_keycode(self.keymap.ctrl_code, true);
                }
                if mods.alt {
                    self.send_keycode(self.keymap.alt_code, true);
                }
                if mods.super_key {
                    self.send_keycode(self.keymap.super_code, true);
                }
                self.send_keycode(kc, true);
                self.send_keycode(kc, false);
                if mods.super_key {
                    self.send_keycode(self.keymap.super_code, false);
                }
                if mods.alt {
                    self.send_keycode(self.keymap.alt_code, false);
                }
                if mods.ctrl {
                    self.send_keycode(self.keymap.ctrl_code, false);
                }
                if use_shift {
                    self.send_keycode(self.keymap.shift_code, false);
                }
            }
        }
        if !self.batching_input {
            let _ = self.conn.flush();
        }
    }
}

impl DisplayBackend for LinuxBackend {
    fn poll_fd(&self) -> Option<RawFd> {
        Some(self.conn.stream().as_raw_fd())
    }

    fn begin_input_batch(&mut self) {
        self.batching_input = true;
    }

    fn end_input_batch(&mut self) {
        self.batching_input = false;
        let _ = self.conn.flush();
    }

    fn info(&self) -> WindowSnapshot {
        WindowSnapshot {
            app_name: self.app_name.clone(),
            app_pid: self.app_pid,
            window_id: self.active_window.unwrap_or(self.root) as u64,
            width: self.pane_w,
            height: self.pane_h,
            logical_width: ((self.pane_w as f32) / self.dpr).round().max(1.0) as u32,
            logical_height: ((self.pane_h as f32) / self.dpr).round().max(1.0) as u32,
            dpr: self.dpr,
            display: self.display_name.clone(),
        }
    }

    fn window_title(&self) -> Option<String> {
        let win = self.active_window.or_else(|| self.managed_windows.last().copied())?;
        // Try EWMH _NET_WM_NAME (UTF-8) first, then legacy WM_NAME
        if let Ok(cookie) = self.conn.get_property(
            false,
            win,
            self.atoms.net_wm_name,
            self.atoms.utf8_string,
            0,
            256,
        ) {
            if let Ok(reply) = cookie.reply() {
                if !reply.value.is_empty() {
                    let s = String::from_utf8_lossy(&reply.value).trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }
        if let Ok(cookie) = self.conn.get_property(
            false,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            0,
            256,
        ) {
            if let Ok(reply) = cookie.reply() {
                if !reply.value.is_empty() {
                    let s = String::from_utf8_lossy(&reply.value).trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }
        None
    }

    fn poll_events(&mut self) -> bool {
        let mut had_damage = self.damaged;
        self.damaged = false;

        loop {
            match self.conn.poll_for_event() {
                Ok(Some(ev)) => match ev {
                    Event::MapRequest(mr) => {
                        self.handle_map_request(mr.window);
                        had_damage = true;
                    }
                    Event::ConfigureRequest(cr) => {
                        self.handle_configure_request(cr);
                        had_damage = true;
                    }
                    Event::MapNotify(mn) => {
                        // Also catch windows mapped without redirect (override-redirect or existing display)
                        if mn.window != self.wm_check_win && !mn.override_redirect {
                            if !self.managed_windows.contains(&mn.window)
                                && !self.transient_windows.contains(&mn.window)
                            {
                                if self.owns_wm && !self.is_transient_or_popup(mn.window) {
                                    self.managed_windows.push(mn.window);
                                    self.fit_main_window(mn.window);
                                    self.focus_window(mn.window);
                                    self.update_client_list();
                                }
                                self.ever_had_window = true;
                            }
                        }
                        had_damage = true;
                    }
                    Event::DestroyNotify(dn) => {
                        self.handle_window_removed(dn.window);
                        had_damage = true;
                    }
                    Event::UnmapNotify(un) => {
                        if self.transient_windows.contains(&un.window) {
                            self.transient_windows.remove(&un.window);
                        }
                        had_damage = true;
                    }
                    Event::DamageNotify(_) => {
                        if let Some(did) = self.damage_id {
                            let _ = self.conn.damage_subtract(did, 0u32, 0u32);
                        }
                        had_damage = true;
                    }
                    Event::ClientMessage(cm) => {
                        if cm.type_ == self.atoms.net_active_window {
                            self.focus_window(cm.window);
                        } else if cm.type_ == self.atoms.net_close_window {
                            let _ = send_wm_delete(&self.conn, cm.window, &self.atoms);
                        }
                        had_damage = true;
                    }
                    _ => {}
                },
                Ok(None) => break,
                Err(_) => break,
            }
        }
        if had_damage {
            let _ = self.conn.flush();
        }
        had_damage
    }

    fn capture_bgra(&mut self, out_bgra: &mut Vec<u8>) -> Result<Option<(usize, usize)>, String> {
        let w = self.pane_w.min(self.canvas_w) as usize;
        let h = self.pane_h.min(self.canvas_h) as usize;
        if w == 0 || h == 0 {
            return Ok(None);
        }

        let needed = w * h * 4;
        if out_bgra.len() != needed {
            out_bgra.resize(needed, 0);
        }

        if let Some(ref shm) = self.shm {
            if needed <= shm.size {
                let reply = self
                    .conn
                    .shm_get_image(
                        self.root,
                        0,
                        0,
                        w as u16,
                        h as u16,
                        !0u32,
                        ImageFormat::Z_PIXMAP.into(),
                        shm.seg,
                        0,
                    )
                    .map_err(|e| format!("shm_get_image send: {e}"))?
                    .reply()
                    .map_err(|e| format!("shm_get_image reply: {e}"))?;
                let _ = reply;
                let src = unsafe { std::slice::from_raw_parts(shm.ptr, needed) };
                out_bgra.copy_from_slice(src);
                return Ok(Some((w, h)));
            }
        }

        // Fallback: standard GetImage
        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                0,
                0,
                w as u16,
                h as u16,
                !0u32,
            )
            .map_err(|e| format!("get_image send: {e}"))?
            .reply()
            .map_err(|e| format!("get_image reply: {e}"))?;

        if reply.data.len() >= needed {
            out_bgra.copy_from_slice(&reply.data[..needed]);
            return Ok(Some((w, h)));
        }
        Ok(None)
    }

    fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let nw = width.clamp(64, self.canvas_w);
        let nh = height.clamp(64, self.canvas_h);
        if nw == self.pane_w && nh == self.pane_h {
            return Ok(());
        }
        self.pane_w = nw;
        self.pane_h = nh;
        if self.owns_wm {
            self.update_workarea();
            for &win in &self.managed_windows {
                self.fit_main_window(win);
            }
            for &win in &self.transient_windows {
                self.fit_transient_window(win);
            }
            let _ = self.conn.flush();
        }
        self.damaged = true;
        debug_log!("linux backend resized to {}x{}", nw, nh);
        Ok(())
    }

    fn inject_mouse(&mut self, x: i32, y: i32, kind: MouseKind, _mods: Modifiers) {
        let cx = x.clamp(0, (self.pane_w as i32 - 1).max(0)) as i16;
        let cy = y.clamp(0, (self.pane_h as i32 - 1).max(0)) as i16;

        // Always position cursor at exact pixel first
        let _ = self
            .conn
            .xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, 0, self.root, cx, cy, 0);

        match kind {
            MouseKind::Move => {}
            MouseKind::Press(btn) => {
                // Ensure active window has keyboard focus on click
                if let Some(win) = self.active_window {
                    let _ = self.conn.set_input_focus(
                        InputFocus::POINTER_ROOT,
                        win,
                        x11rb::CURRENT_TIME,
                    );
                }
                let code = x11_mouse_button(btn);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_PRESS_EVENT, code, 0, self.root, 0, 0, 0);
            }
            MouseKind::Release(btn) => {
                let code = x11_mouse_button(btn);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, code, 0, self.root, 0, 0, 0);
            }
            MouseKind::ScrollUp => {
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_PRESS_EVENT, 4, 0, self.root, 0, 0, 0);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, 4, 0, self.root, 0, 0, 0);
            }
            MouseKind::ScrollDown => {
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_PRESS_EVENT, 5, 0, self.root, 0, 0, 0);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, 5, 0, self.root, 0, 0, 0);
            }
            MouseKind::ScrollLeft => {
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_PRESS_EVENT, 6, 0, self.root, 0, 0, 0);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, 6, 0, self.root, 0, 0, 0);
            }
            MouseKind::ScrollRight => {
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_PRESS_EVENT, 7, 0, self.root, 0, 0, 0);
                let _ = self
                    .conn
                    .xtest_fake_input(xproto::BUTTON_RELEASE_EVENT, 7, 0, self.root, 0, 0, 0);
            }
        }
        if !self.batching_input {
            let _ = self.conn.flush();
        }
    }

    fn inject_key(&mut self, code: KeyCode, mods: Modifiers, kind: KeyEventKind) {
        if let Some(sym) = keycode_to_keysym(code) {
            self.send_keysym(sym, mods, kind);
        }
    }

    fn inject_text(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                self.send_keysym(0xff0d, Modifiers::default(), KeyEventKind::Tap);
            } else if ch == '\t' {
                self.send_keysym(0xff09, Modifiers::default(), KeyEventKind::Tap);
            } else if let Some(sym) = keycode_to_keysym(KeyCode::Char(ch)) {
                self.send_keysym(sym, Modifiers::default(), KeyEventKind::Tap);
            }
        }
    }

    fn is_alive(&mut self) -> bool {
        if self.shut_down {
            return false;
        }
        if let Some(ref mut xvfb) = self.xvfb {
            if let Ok(Some(_)) = xvfb.try_wait() {
                return false;
            }
        }
        let child_exited = match self.app_child {
            Some(ref mut c) => matches!(c.try_wait(), Ok(Some(_))),
            None => false,
        };
        if child_exited {
            // Some apps (like browsers or launcher wrappers) fork and exit the parent process;
            // keep alive as long as we still have mapped windows, or during initial 2s grace!
            if self.ever_had_window && self.managed_windows.is_empty() {
                return false;
            }
            if !self.ever_had_window && self.launched_at.elapsed() > Duration::from_secs(3) {
                return false;
            }
        } else if self.ever_had_window && self.managed_windows.is_empty() && self.transient_windows.is_empty() {
            // All windows were closed by the user inside the app
            if self.launched_at.elapsed() > Duration::from_secs(1) {
                return false;
            }
        }
        true
    }

    fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;

        // Ask managed windows to close politely first
        if !self.keep_running {
            for &win in &self.managed_windows {
                let _ = send_wm_delete(&self.conn, win, &self.atoms);
            }
            let _ = self.conn.flush();
        }

        if let Some(ref mut shm) = self.shm {
            shm.detach(&self.conn);
        }
        if let Some(did) = self.damage_id.take() {
            let _ = self.conn.damage_destroy(did);
        }
        let _ = self.conn.flush();

        if !self.keep_running {
            if let Some(ref mut child) = self.app_child {
                let pid = child.id() as libc::pid_t;
                // Terminate process group if possible, then child
                unsafe {
                    libc::kill(-pid, libc::SIGTERM);
                    libc::kill(pid, libc::SIGTERM);
                }
                let deadline = Instant::now() + Duration::from_millis(600);
                while Instant::now() < deadline {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        if let Some(ref mut xvfb) = self.xvfb {
            let _ = xvfb.kill();
            let _ = xvfb.wait();
        }

        if let Some(ref dir) = self.temp_profile {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl Drop for LinuxBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn setup_ewmh_wm(
    conn: &RustConnection,
    root: Window,
    wm_check_win: Window,
    atoms: &Atoms,
    pane_w: u32,
    pane_h: u32,
) -> Result<(), String> {
    conn.create_window(
        0,
        wm_check_win,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &xproto::CreateWindowAux::new(),
    )
    .map_err(|e| format!("create wm_check_win: {e}"))?;

    let _ = conn.change_property32(
        PropMode::REPLACE,
        wm_check_win,
        atoms.net_supporting_wm_check,
        AtomEnum::WINDOW,
        &[wm_check_win],
    );
    let _ = conn.change_property8(
        PropMode::REPLACE,
        wm_check_win,
        atoms.net_wm_name,
        atoms.utf8_string,
        b"terminal-app",
    );
    let _ = conn.change_property32(
        PropMode::REPLACE,
        root,
        atoms.net_supporting_wm_check,
        AtomEnum::WINDOW,
        &[wm_check_win],
    );
    let supported = [
        atoms.net_supported,
        atoms.net_supporting_wm_check,
        atoms.net_wm_name,
        atoms.net_active_window,
        atoms.net_workarea,
        atoms.net_client_list,
        atoms.net_wm_state,
        atoms.net_wm_state_max_h,
        atoms.net_wm_state_max_v,
        atoms.net_wm_state_fullscreen,
        atoms.net_close_window,
    ];
    let _ = conn.change_property32(
        PropMode::REPLACE,
        root,
        atoms.net_supported,
        AtomEnum::ATOM,
        &supported,
    );
    let _ = conn.change_property32(
        PropMode::REPLACE,
        root,
        atoms.net_workarea,
        AtomEnum::CARDINAL,
        &[0, 0, pane_w, pane_h],
    );

    let aux = ChangeWindowAttributesAux::new().event_mask(
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
    );
    conn.change_window_attributes(root, &aux)
        .map_err(|e| format!("failed to claim root SubstructureRedirect: {e}"))?
        .check()
        .map_err(|e| format!("another WM is active on this display: {e}"))?;

    conn.flush().map_err(|e| format!("flush: {e}"))?;
    Ok(())
}

fn send_wm_delete(conn: &RustConnection, win: Window, atoms: &Atoms) -> Result<(), String> {
    let ev = xproto::ClientMessageEvent::new(
        32,
        win,
        atoms.wm_protocols,
        [atoms.wm_delete_window, x11rb::CURRENT_TIME, 0, 0, 0],
    );
    conn.send_event(false, win, EventMask::NO_EVENT, ev)
        .map_err(|e| format!("send_event: {e}"))?;
    Ok(())
}

/// Spawns `Xvfb` using `-displayfd` so the X server picks a free display and notifies us once ready.
fn spawn_xvfb(canvas_w: u32, canvas_h: u32) -> Result<(String, Child), String> {
    let xvfb_bin = find_in_path("Xvfb")
        .ok_or_else(|| "Xvfb not found in PATH. Install it with: sudo apt install xvfb".to_string())?;

    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(format!("pipe failed: {}", std::io::Error::last_os_error()));
    }
    let read_fd: RawFd = fds[0];
    let write_fd: RawFd = fds[1];

    // Keep write_fd inheritable across exec, mark read_fd CLOEXEC
    unsafe {
        let flags = libc::fcntl(read_fd, libc::F_GETFD);
        libc::fcntl(read_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        let wflags = libc::fcntl(write_fd, libc::F_GETFD);
        libc::fcntl(write_fd, libc::F_SETFD, wflags & !libc::FD_CLOEXEC);
    }

    let screen_arg = format!("{canvas_w}x{canvas_h}x24");
    let child = Command::new(&xvfb_bin)
        .args([
            "-displayfd",
            &write_fd.to_string(),
            "-screen",
            "0",
            &screen_arg,
            "-fakescreenfps",
            "120",
            "+extension",
            "RANDR",
            "+extension",
            "MIT-SHM",
            "+extension",
            "DAMAGE",
            "+extension",
            "XTEST",
            "-nolisten",
            "tcp",
            "-ac",
            "-br",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            format!("failed to spawn Xvfb: {e}")
        })?;

    // Close write end in parent so EOF is observed if Xvfb crashes
    unsafe {
        libc::close(write_fd);
    }

    let mut reader = unsafe { fs::File::from_raw_fd(read_fd) };
    let mut num_str = String::new();
    let mut buf = [0u8; 32];
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if Instant::now() > deadline {
            return Err("timed out waiting for Xvfb to initialize".into());
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                num_str.push_str(&String::from_utf8_lossy(&buf[..n]));
                if num_str.contains('\n') {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading Xvfb displayfd failed: {e}")),
        }
    }

    let num = num_str.trim();
    if num.is_empty() {
        return Err("Xvfb exited before reporting a display number".into());
    }
    Ok((format!(":{num}"), child))
}

fn spawn_linux_app(
    cfg: &LaunchConfig,
    display: &str,
    pane_w: u32,
    pane_h: u32,
) -> Result<(String, Child, Option<PathBuf>), String> {
    let mut app_target = cfg.app.trim().to_string();
    let mut extra_args = cfg.app_args.clone();

    // If the user passed a bare URL (`terminal-app open http://localhost:8000`), open in browser!
    if app_target.starts_with("http://")
        || app_target.starts_with("https://")
        || app_target.starts_with("file://")
    {
        extra_args.insert(0, app_target);
        app_target = "chrome".into();
    }

    let lower = app_target.to_lowercase();
    let mut temp_profile = None;

    let dpr = cfg.dpr.clamp(0.5, 4.0);
    let logical_w = ((pane_w as f32) / dpr).round().max(120.0) as u32;
    let logical_h = ((pane_h as f32) / dpr).round().max(120.0) as u32;

    let (bin, args, display_name) = if matches!(
        lower.as_str(),
        "chrome" | "google-chrome" | "google chrome" | "chromium" | "chromium-browser" | "browser"
    ) {
        if let Some(chrome_bin) = browser::find_chrome() {
            let profile = match &cfg.profile_dir {
                Some(p) => PathBuf::from(p),
                None => {
                    let p = std::env::temp_dir()
                        .join(format!("terminal-app-chrome-{}", std::process::id()));
                    let _ = fs::create_dir_all(&p);
                    temp_profile = Some(p.clone());
                    p
                }
            };
            let mut a = vec![
                format!("--user-data-dir={}", profile.display()),
                format!("--force-device-scale-factor={dpr:.2}"),
                format!("--window-size={logical_w},{logical_h}"),
                "--window-position=0,0".into(),
                "--no-first-run".into(),
                "--no-default-browser-check".into(),
                "--enable-smooth-scrolling".into(),
                "--disable-gpu".into(),
                "--disable-dev-shm-usage".into(),
                "--no-sandbox".into(),
                "--test-type".into(),
                "--password-store=basic".into(),
                "--use-mock-keychain".into(),
                "--disable-component-update".into(),
                "--disable-background-networking".into(),
                "--disable-sync".into(),
                "--disable-features=TranslateUI".into(),
            ];
            if std::env::var_os("HTTP_PROXY").is_none()
                && std::env::var_os("http_proxy").is_none()
                && std::env::var_os("HTTPS_PROXY").is_none()
                && std::env::var_os("https_proxy").is_none()
            {
                a.push("--no-proxy-server".into());
            }
            if cfg.mobile_ua {
                a.push("--enable-viewport".into());
            }
            if cfg.app_mode {
                if let Some(url) = extra_args
                    .iter()
                    .find(|s| {
                        s.starts_with("http://")
                            || s.starts_with("https://")
                            || s.starts_with("file://")
                            || s.starts_with("data:")
                    })
                    .cloned()
                {
                    a.push(format!("--app={url}"));
                    extra_args.retain(|s| s != &url);
                } else {
                    a.push("--new-window".into());
                }
            } else {
                a.push("--new-window".into());
            }
            a.extend(extra_args);
            (chrome_bin, a, "Chrome".to_string())
        } else if let Some(ff) = find_in_path("firefox") {
            let profile = std::env::temp_dir()
                .join(format!("terminal-app-firefox-{}", std::process::id()));
            let _ = fs::create_dir_all(&profile);
            let _ = fs::write(
                profile.join("user.js"),
                format!("user_pref(\"layout.css.devPixelsPerPx\", \"{dpr:.2}\");\n"),
            );
            temp_profile = Some(profile.clone());
            let mut a = vec![
                "-no-remote".into(),
                "-profile".into(),
                profile.display().to_string(),
                "--width".into(),
                logical_w.to_string(),
                "--height".into(),
                logical_h.to_string(),
            ];
            a.extend(extra_args);
            (ff, a, "Firefox".to_string())
        } else {
            return Err(
                "No Chrome/Chromium or Firefox found. Run `terminal-app browser install` to install Chrome automatically (no sudo required)."
                    .into(),
            );
        }
    } else if lower == "firefox" {
        let ff = find_in_path("firefox").ok_or_else(|| "firefox not found in PATH".to_string())?;
        let profile = match &cfg.profile_dir {
            Some(p) => PathBuf::from(p),
            None => {
                let p = std::env::temp_dir()
                    .join(format!("terminal-app-firefox-{}", std::process::id()));
                let _ = fs::create_dir_all(&p);
                let _ = fs::write(
                    p.join("user.js"),
                    format!("user_pref(\"layout.css.devPixelsPerPx\", \"{dpr:.2}\");\n"),
                );
                temp_profile = Some(p.clone());
                p
            }
        };
        let mut a = vec![
            "-no-remote".into(),
            "-profile".into(),
            profile.display().to_string(),
            "--width".into(),
            logical_w.to_string(),
            "--height".into(),
            logical_h.to_string(),
        ];
        a.extend(extra_args);
        (ff, a, "Firefox".to_string())
    } else if lower == "calculator" || lower == "calc" {
        let bin = ["gnome-calculator", "kcalc", "galculator", "mate-calc", "xcalc"]
            .iter()
            .find_map(|c| find_in_path(c))
            .ok_or_else(|| "No calculator app found (tried gnome-calculator, kcalc, galculator, xcalc)".to_string())?;
        (bin, extra_args, "Calculator".to_string())
    } else if let Some(p) = resolve_executable_or_desktop(&app_target) {
        let label = Path::new(&app_target)
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(&app_target)
            .to_string();
        (p.0, {
            let mut v = p.1;
            v.extend(extra_args);
            v
        }, label)
    } else {
        return Err(format!(
            "Couldn't find application \"{app_target}\" in PATH or desktop entries."
        ));
    };

    let gdk_scale = (dpr.round() as u32).max(1).to_string();
    let mut cmd = Command::new(&bin);
    cmd.args(&args)
        .env("DISPLAY", display)
        .env("GDK_BACKEND", "x11")
        .env("GDK_SCALE", &gdk_scale)
        .env("QT_QPA_PLATFORM", "xcb")
        .env("QT_SCALE_FACTOR", format!("{dpr:.2}"))
        .env("SDL_VIDEODRIVER", "x11")
        .env("MOZ_ENABLE_WAYLAND", "0")
        .env("ELECTRON_OZONE_PLATFORM_HINT", "x11")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // Start app in its own process group so shutdown cleanly terminates child processes
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {}: {e}", bin.display()))?;

    Ok((display_name, child, temp_profile))
}

fn resolve_executable_or_desktop(query: &str) -> Option<(PathBuf, Vec<String>)> {
    let p = Path::new(query);
    if p.is_file() {
        return Some((p.to_path_buf(), Vec::new()));
    }
    if let Some(found) = find_in_path(query) {
        return Some((found, Vec::new()));
    }
    // Search .desktop files by Name=
    let q_low = query.to_lowercase();
    for dir in desktop_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(OsStr::to_str) != Some("desktop") {
                continue;
            }
            if let Some((name, exec)) = parse_desktop_file(&path) {
                if name.to_lowercase() == q_low
                    || path
                        .file_stem()
                        .and_then(OsStr::to_str)
                        .map(|s| s.eq_ignore_ascii_case(query))
                        .unwrap_or(false)
                {
                    let mut parts = split_exec_command(&exec);
                    if !parts.is_empty() {
                        let bin_str = parts.remove(0);
                        if let Some(bin) = find_in_path(&bin_str).or_else(|| {
                            let bp = PathBuf::from(&bin_str);
                            bp.is_file().then_some(bp)
                        }) {
                            return Some((bin, parts));
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn list_apps() -> Vec<AppInfo> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    if let Some(chrome) = browser::find_chrome() {
        seen.insert("chrome".to_string());
        apps.push(AppInfo {
            name: "Chrome".into(),
            command: chrome.display().to_string(),
            running: false,
        });
    }
    if let Some(ff) = find_in_path("firefox") {
        seen.insert("firefox".to_string());
        apps.push(AppInfo {
            name: "Firefox".into(),
            command: ff.display().to_string(),
            running: false,
        });
    }

    for dir in desktop_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(OsStr::to_str) != Some("desktop") {
                continue;
            }
            if let Some((name, exec)) = parse_desktop_file(&path) {
                let key = name.to_lowercase();
                if seen.insert(key) {
                    apps.push(AppInfo {
                        name,
                        command: exec,
                        running: false,
                    });
                }
            }
        }
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/var/lib/snapd/desktop/applications"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    dirs
}

fn parse_desktop_file(path: &Path) -> Option<(String, String)> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut no_display = false;
    let mut is_terminal = false;

    for line in content.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_entry = l == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(v) = l.strip_prefix("Name=") {
            if name.is_none() {
                name = Some(v.to_string());
            }
        } else if let Some(v) = l.strip_prefix("Exec=") {
            exec = Some(v.to_string());
        } else if l == "NoDisplay=true" || l == "Hidden=true" {
            no_display = true;
        } else if l == "Terminal=true" {
            is_terminal = true;
        }
    }
    if no_display || is_terminal {
        return None;
    }
    Some((name?, exec?))
}

fn split_exec_command(exec: &str) -> Vec<String> {
    exec.split_whitespace()
        .filter(|tok| !tok.starts_with('%'))
        .map(|s| s.trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn x11_mouse_button(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
        MouseButton::Back => 8,
        MouseButton::Forward => 9,
    }
}

fn keycode_to_keysym(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::Enter => 0xff0d,
        KeyCode::Tab => 0xff09,
        KeyCode::Backspace => 0xff08,
        KeyCode::Escape => 0xff1b,
        KeyCode::Up => 0xff52,
        KeyCode::Down => 0xff54,
        KeyCode::Left => 0xff51,
        KeyCode::Right => 0xff53,
        KeyCode::Home => 0xff50,
        KeyCode::End => 0xff57,
        KeyCode::PageUp => 0xff55,
        KeyCode::PageDown => 0xff56,
        KeyCode::Insert => 0xff63,
        KeyCode::Delete => 0xffff,
        KeyCode::F(n) if (1..=12).contains(&n) => 0xffbe + (n as u32 - 1),
        KeyCode::F(_) => return None,
        KeyCode::Char(ch) => {
            let cp = ch as u32;
            if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
                cp
            } else {
                // Standard X11 Unicode keysym encoding
                0x0100_0000 | cp
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xvfb_backend_captures_and_resizes_mobile_to_desktop() {
        if find_in_path("Xvfb").is_none() {
            return;
        }
        // Prefer lightweight xclock on CI runners for fast deterministic startup; fallback to Chrome/Calculator.
        let app = if find_in_path("xclock").is_some() {
            "xclock"
        } else if browser::find_chrome().is_some() {
            "chrome"
        } else if find_in_path("gnome-calculator").is_some() {
            "gnome-calculator"
        } else {
            return;
        };

        let cfg = LaunchConfig {
            app: app.to_string(),
            app_args: if app == "chrome" {
                vec!["data:text/html,<body style='background:rgb(40,120,220)'><h1>Hello</h1></body>".into()]
            } else {
                vec![]
            },
            width: 735,
            height: 1350,
            dpr: 2.0,
            fps: 30,
            app_mode: false,
            mobile_ua: true,
            window_title: None,
            keep_running: false,
            no_virtual_display: false,
            display_override: None,
            profile_dir: None,
        };

        let mut backend = LinuxBackend::launch(cfg).expect("LinuxBackend::launch failed");
        let mut rgba = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut got_non_black = false;

        while Instant::now() < deadline {
            backend.poll_events();
            if let Ok(Some((w, h))) = backend.capture_bgra(&mut rgba) {
                assert_eq!((w, h), (735, 1350));
                if rgba.chunks_exact(4).any(|px| px[0] > 10 || px[1] > 10 || px[2] > 10) {
                    got_non_black = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        assert!(got_non_black, "expected rendered non-black pixels from {app} in Xvfb");

        // Now resize dynamically from mobile portrait (735x1350) to desktop landscape (1440x900)
        backend.resize(1440, 900).expect("resize failed");
        std::thread::sleep(Duration::from_millis(150));
        backend.poll_events();
        let dims = backend.capture_bgra(&mut rgba).expect("capture after resize failed");
        assert_eq!(dims, Some((1440, 900)));

        // Verify mouse & keyboard injection don't error
        backend.inject_mouse(100, 100, MouseKind::Move, Modifiers::default());
        backend.inject_mouse(100, 100, MouseKind::Press(MouseButton::Left), Modifiers::default());
        backend.inject_mouse(100, 100, MouseKind::Release(MouseButton::Left), Modifiers::default());
        backend.inject_key(KeyCode::Char('a'), Modifiers::default(), KeyEventKind::Tap);

        backend.shutdown();
        assert!(!backend.is_alive());
    }
}
