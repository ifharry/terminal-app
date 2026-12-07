//! `terminal-app doctor`: checks platform dependencies, permissions, browsers, and terminal capabilities.

use crate::agent;
use crate::browser;
use crate::log;
use crate::tty::{TransportPref, Tty};

pub fn run() -> i32 {
    let mut issues = 0;
    println!(
        "terminal-app {} ({}-{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("  log file: {}", log::log_path().display());

    // Terminal environment check
    let tty = Tty::new();
    let term_env = std::env::var("TERM").unwrap_or_default();
    if tty.is_tty() && term_env != "dumb" {
        let sz = tty.size();
        println!(
            "  terminal: {}x{} cells, {}x{} px (TERM={}, TERM_PROGRAM={})",
            sz.cols,
            sz.rows,
            sz.width_px,
            sz.height_px,
            std::env::var("TERM").unwrap_or_default(),
            std::env::var("TERM_PROGRAM").unwrap_or_default()
        );
        if tty.enter_raw().is_ok() {
            let transport = tty.probe_kitty_transport(TransportPref::Auto);
            let kbd = tty.probe_kitty_keyboard();
            tty.restore_raw();
            match transport {
                Some(t) => println!("  [ok] Kitty graphics protocol supported ({t:?})"),
                None => {
                    println!("  [warn] Kitty graphics protocol did not respond (run inside Rex, Ghostty, or kitty)");
                    issues += 1;
                }
            }
            println!(
                "  [{}] Kitty keyboard protocol {}",
                if kbd { "ok" } else { "info" },
                if kbd { "supported" } else { "not reported (falling back to xterm keys)" }
            );
        }
    } else {
        println!("  [info] stdout is not a TTY (skipped live Kitty graphics probe)");
    }

    // Platform checks
    #[cfg(target_os = "linux")]
    {
        match crate::backend::linux::find_in_path("Xvfb") {
            Some(p) => println!("  [ok] Xvfb found at {}", p.display()),
            None => {
                println!("  [fail] Xvfb not found — install with: sudo apt install xvfb");
                issues += 1;
            }
        }
        match browser::find_chrome() {
            Some(p) => println!("  [ok] Chrome/Chromium found at {}", p.display()),
            None => println!("  [info] No Chrome/Chromium found (run `terminal-app browser install` to install Chrome for Testing without sudo)"),
        }
        if let Some(ff) = crate::backend::linux::find_in_path("firefox") {
            println!("  [ok] Firefox found at {}", ff.display());
        }
    }

    #[cfg(target_os = "macos")]
    {
        let (ax, screen) = crate::backend::macos::check_permissions(false);
        if ax {
            println!("  [ok] Accessibility permission granted");
        } else {
            println!("  [fail] Accessibility permission missing (System Settings > Privacy & Security > Accessibility)");
            issues += 1;
        }
        if screen {
            println!("  [ok] Screen Recording permission granted");
        } else {
            println!("  [fail] Screen Recording permission missing (System Settings > Privacy & Security > Screen Recording)");
            issues += 1;
        }
        match browser::find_chrome() {
            Some(p) => println!("  [ok] Chrome found at {}", p.display()),
            None => println!("  [info] Chrome not found (Safari can still be used, or run `terminal-app browser install`)"),
        }
    }

    // Active panes
    let panes = agent::list_panes();
    println!("  active panes: {}", panes.len());
    for p in panes {
        println!("    - {} (pid {}, {}x{}, {})", p.app, p.pid, p.width, p.height, p.display);
    }

    if issues == 0 {
        println!("All checks passed.");
        0
    } else {
        println!("{issues} issue(s) found.");
        1
    }
}
