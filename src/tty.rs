use std::io;
use std::os::unix::io::RawFd;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TtySize {
    pub rows: u16,
    pub cols: u16,
    pub width_px: u16,
    pub height_px: u16,
}

impl TtySize {
    pub fn cell_width(&self) -> usize {
        if self.cols > 0 && self.width_px > 0 {
            (self.width_px as usize / self.cols as usize).max(1)
        } else {
            8
        }
    }

    pub fn cell_height(&self) -> usize {
        if self.rows > 0 && self.height_px > 0 {
            (self.height_px as usize / self.rows as usize).max(1)
        } else {
            16
        }
    }

    /// Effective pixel dimensions (falls back to cell estimate if terminal reports 0px).
    pub fn effective_pixels(&self) -> (usize, usize) {
        if self.width_px > 0 && self.height_px > 0 {
            (self.width_px as usize, self.height_px as usize)
        } else {
            (
                (self.cols as usize).max(80) * 10,
                (self.rows as usize).max(24) * 20,
            )
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyTransport {
    /// Local POSIX shared memory (`t=s`) — zero-copy when terminal is on same host.
    Shm,
    /// Direct inline zlib-compressed RGBA (`t=d,f=32,o=z`) — works locally AND over remote Rex/SSH!
    DirectZlib,
    /// Direct inline uncompressed RGBA (`t=d,f=32`).
    DirectRaw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportPref {
    Auto,
    Direct,
    Shm,
}

pub struct Tty {
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    original: Mutex<Option<libc::termios>>,
    write_lock: Mutex<()>,
    ui_active: Mutex<bool>,
}

impl Tty {
    pub fn new() -> Self {
        Self {
            stdin_fd: libc::STDIN_FILENO,
            stdout_fd: libc::STDOUT_FILENO,
            original: Mutex::new(None),
            write_lock: Mutex::new(()),
            ui_active: Mutex::new(false),
        }
    }

    pub fn is_tty(&self) -> bool {
        unsafe { libc::isatty(self.stdin_fd) == 1 && libc::isatty(self.stdout_fd) == 1 }
    }

    pub fn size(&self) -> TtySize {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(self.stdout_fd, libc::TIOCGWINSZ, &mut ws) };
        if rc == 0 {
            TtySize {
                rows: ws.ws_row.max(1),
                cols: ws.ws_col.max(1),
                width_px: ws.ws_xpixel,
                height_px: ws.ws_ypixel,
            }
        } else {
            TtySize {
                rows: 24,
                cols: 80,
                width_px: 0,
                height_px: 0,
            }
        }
    }

    pub fn enter_raw(&self) -> io::Result<()> {
        let mut guard = self.original.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.stdin_fd, &mut orig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = orig;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(self.stdin_fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        *guard = Some(orig);
        Ok(())
    }

    pub fn restore_raw(&self) {
        let mut guard = self.original.lock().unwrap();
        if let Some(orig) = guard.take() {
            unsafe {
                libc::tcsetattr(self.stdin_fd, libc::TCSANOW, &orig);
            }
        }
    }

    pub fn enter_ui(&self, enable_kitty_kbd: bool) {
        let mut active = self.ui_active.lock().unwrap();
        if *active {
            return;
        }
        *active = true;
        drop(active);

        // Alt screen, hide cursor, clear, all-motion SGR pixel mouse, focus events, bracketed paste
        let mut seq = String::from(
            "\x1b[?1049h\x1b[?25l\x1b[2J\x1b[?1003h\x1b[?1006h\x1b[?1016h\x1b[?1004h\x1b[?2004h",
        );
        if enable_kitty_kbd {
            // Flag 1 (disambiguate) + Flag 2 (report event types: press/repeat/release)
            seq.push_str("\x1b[>3u");
        }
        self.write_str(&seq);
    }

    pub fn leave_ui(&self, enable_kitty_kbd: bool) {
        let mut active = self.ui_active.lock().unwrap();
        if !*active {
            return;
        }
        *active = false;
        drop(active);

        let mut seq = String::new();
        if enable_kitty_kbd {
            seq.push_str("\x1b[<u");
        }
        seq.push_str(
            "\x1b[?2004l\x1b[?1004l\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?25h\x1b[?1049l",
        );
        self.write_str(&seq);
    }

    pub fn write_str(&self, s: &str) {
        self.write_bytes(s.as_bytes());
    }

    /// Sets the terminal/tab title (`OSC 0`), stripping control characters.
    pub fn set_window_title(&self, title: &str) {
        let clean: String = title
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        if !clean.is_empty() {
            self.write_str(&format!("\x1b]0;{clean}\x1b\\"));
        }
    }

    /// Emits Rex Program Status Protocol (`OSC 7501`) with `app=<slug>` (used by Rex for
    /// grouping, filtering, and built-in app icons) and optional human-readable title.
    pub fn set_program_status(&self, app_slug: &str, state: &str, title: Option<&str>) {
        let mut seq = format!("\x1b]7501;state={state}:app={app_slug}");
        if let Some(t) = title {
            let clean: String = t.chars().filter(|c| !c.is_control()).take(128).collect();
            if !clean.is_empty() {
                let b64 = base64::engine::general_purpose::STANDARD.encode(clean.as_bytes());
                seq.push_str(&format!(":title={b64}"));
            }
        }
        seq.push_str("\x1b\\");
        self.write_str(&seq);
    }

    pub fn clear_program_status(&self) {
        self.write_str("\x1b]7501;state=clear\x1b\\");
    }

    pub fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let _guard = self.write_lock.lock().unwrap();
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    self.stdout_fd,
                    bytes.as_ptr().add(off) as *const libc::c_void,
                    bytes.len() - off,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted || err.kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                return;
            }
            off += n as usize;
        }
    }

    pub fn read_stdin(&self, buf: &mut [u8], timeout_ms: i32) -> io::Result<usize> {
        let mut pfd = libc::pollfd {
            fd: self.stdin_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(0);
            }
            return Err(err);
        }
        if rc == 0 {
            return Ok(0);
        }
        if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
            && (pfd.revents & libc::POLLIN) == 0
        {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdin closed"));
        }
        let n = unsafe { libc::read(self.stdin_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted || err.kind() == io::ErrorKind::WouldBlock {
                return Ok(0);
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "stdin eof"));
        }
        Ok(n as usize)
    }

    /// Probes the host terminal for Kitty graphics transport support.
    pub fn probe_kitty_transport(&self, pref: TransportPref) -> Option<KittyTransport> {
        // When SSH_CONNECTION is set, shared memory across hosts can never work.
        let is_ssh = std::env::var_os("SSH_CONNECTION").is_some()
            || std::env::var_os("SSH_CLIENT").is_some();

        if pref == TransportPref::Shm || (pref == TransportPref::Auto && !is_ssh) {
            if self.probe_shm() {
                return Some(KittyTransport::Shm);
            }
            if pref == TransportPref::Shm {
                return None;
            }
        }

        // Direct zlib-compressed RGBA (works locally AND over remote Rex/SSH!)
        if self.probe_direct_zlib() {
            return Some(KittyTransport::DirectZlib);
        }

        // Direct raw RGBA fallback
        if self.probe_direct_raw() {
            return Some(KittyTransport::DirectRaw);
        }

        None
    }

    /// Probes whether the terminal supports Kitty keyboard protocol (`CSI ? u`).
    pub fn probe_kitty_keyboard(&self) -> bool {
        self.write_str("\x1b[?u");
        let resp = self.read_reply(Duration::from_millis(250), |s| s.contains("\x1b[?") && s.ends_with('u'));
        resp.contains("\x1b[?") && resp.contains('u')
    }

    fn probe_shm(&self) -> bool {
        let name = format!("/tapp{}_probe", std::process::id());
        let c_name = match std::ffi::CString::new(name.as_str()) {
            Ok(c) => c,
            Err(_) => return false,
        };
        unsafe {
            libc::shm_unlink(c_name.as_ptr());
            let fd = libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
            if fd < 0 {
                return false;
            }
            if libc::ftruncate(fd, 4) != 0 {
                libc::close(fd);
                libc::shm_unlink(c_name.as_ptr());
                return false;
            }
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                4,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            );
            libc::close(fd);
            if ptr == libc::MAP_FAILED {
                libc::shm_unlink(c_name.as_ptr());
                return false;
            }
            std::ptr::write_bytes(ptr as *mut u8, 0xff, 4);
            libc::munmap(ptr, 4);
        }

        let b64 = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
        let seq = format!("\x1b_Gi=31337,s=1,v=1,a=q,t=s,f=32;{b64}\x1b\\");
        self.write_str(&seq);
        let resp = self.read_reply(Duration::from_millis(220), |s| {
            s.contains("i=31337") && s.contains("\x1b\\")
        });

        unsafe {
            libc::shm_unlink(c_name.as_ptr());
        }
        resp.contains("i=31337;OK")
    }

    fn probe_direct_zlib(&self) -> bool {
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        if enc.write_all(&[0xff, 0x00, 0x00]).is_err() {
            return false;
        }
        let compressed = match enc.finish() {
            Ok(v) => v,
            Err(_) => return false,
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&compressed);
        let seq = format!("\x1b_Gi=31338,s=1,v=1,a=q,t=d,f=24,o=z;{b64}\x1b\\");
        self.write_str(&seq);
        let resp = self.read_reply(Duration::from_millis(350), |s| {
            s.contains("i=31338") && s.contains("\x1b\\")
        });
        resp.contains("i=31338;OK")
    }

    fn probe_direct_raw(&self) -> bool {
        let b64 = base64::engine::general_purpose::STANDARD.encode([0xffu8, 0x00, 0x00]);
        let seq = format!("\x1b_Gi=31339,s=1,v=1,a=q,t=d,f=24;{b64}\x1b\\");
        self.write_str(&seq);
        let resp = self.read_reply(Duration::from_millis(350), |s| {
            s.contains("i=31339") && s.contains("\x1b\\")
        });
        resp.contains("i=31339;OK")
    }

    fn read_reply<F>(&self, timeout: Duration, done: F) -> String
    where
        F: Fn(&str) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut reply = Vec::new();
        let mut buf = [0u8; 512];
        while Instant::now() < deadline {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(40) as i32;
            match self.read_stdin(&mut buf, rem.max(1)) {
                Ok(0) => continue,
                Ok(n) => {
                    reply.extend_from_slice(&buf[..n]);
                    let s = String::from_utf8_lossy(&reply);
                    if done(&s) {
                        return s.into_owned();
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&reply).into_owned()
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        self.leave_ui(true);
        self.restore_raw();
    }
}
