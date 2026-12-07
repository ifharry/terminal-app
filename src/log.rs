use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_FILE: OnceLock<Mutex<Option<File>>> = OnceLock::new();
static DEBUG_ENABLED: OnceLock<bool> = OnceLock::new();

pub fn log_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    #[cfg(target_os = "macos")]
    {
        home.join("Library/Logs/terminal-app.log")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".local/state/terminal-app/terminal-app.log")
    }
}

pub fn debug_enabled() -> bool {
    *DEBUG_ENABLED.get_or_init(|| std::env::var_os("TERMINAL_APP_DEBUG").is_some())
}

pub fn log_line(msg: &str) {
    let lock = LOG_FILE.get_or_init(|| {
        let path = log_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Mutex::new(file)
    });

    if let Ok(mut guard) = lock.lock() {
        if let Some(ref mut f) = *guard {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let pid = std::process::id();
            let _ = writeln!(f, "{}.{:03} [{}] {}", now.as_secs(), now.subsec_millis(), pid, msg);
        }
    }
}

#[macro_export]
macro_rules! app_log {
    ($($arg:tt)*) => {
        $crate::log::log_line(&format!($($arg)*))
    };
}

#[macro_export]
macro_rules! debug_log {
    ($($arg:tt)*) => {
        if $crate::log::debug_enabled() {
            $crate::log::log_line(&format!($($arg)*));
        }
    };
}
