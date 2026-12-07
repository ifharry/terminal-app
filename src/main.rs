mod agent;
mod backend;
mod bench;
mod browser;
mod doctor;
mod input;
mod kitty;
mod log;
mod pump;
mod rex;
mod session;
mod simd;
mod skill;
mod tty;
mod viewport;

use std::process;

use crate::session::SessionOptions;
use crate::tty::TransportPref;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage(code: i32) -> ! {
    eprintln!(
        "\
terminal-app {VERSION} — run native Linux (headless Xvfb) & macOS GUI apps in a terminal pane

USAGE:
  terminal-app [open] [options] <app | url> [-- <app args...>]

OPTIONS:
  --fps N                 target frame rate (default: 120)
  --transport MODE        kitty transport: auto | direct | shm (default: auto)
  --dpr N                 device pixel ratio override (default: auto — 3x iPhone, 2x MacBook, 1x std)
  --scale N               alias for --dpr
  --mobile                force mobile responsive viewport scaling
  --app                   Chrome frameless app mode (hides tabs, address bar, and infobars)
  --window TITLE          macOS: match window whose title contains TITLE
  --display :N            Linux: attach to an existing X11 display instead of spawning Xvfb
  --profile DIR           browser user-data-dir (default: isolated temporary profile)
  --no-virtual-display    macOS: capture window in-place without CGVirtualDisplay
  --no-hover              don't forward mouse hover motion
  --keep-running          don't terminate the app when the pane closes
  -l, --list              list available apps

IN THE PANE:
  ctrl+q                  close the pane and app
  ctrl+esc                pause / resume keyboard & mouse forwarding

SETUP & UTILITIES:
  terminal-app browser install   download Chrome for Testing locally (no sudo required)
  terminal-app browser path      print the detected Chrome/Chromium binary path
  terminal-app rex install       add command palette actions to Rex (~/.config/rex)
  terminal-app rex uninstall     remove Rex command palette actions
  terminal-app skill setup|status|show|remove
  terminal-app doctor            check dependencies, permissions, and Kitty graphics support
  terminal-app bench             benchmark SIMD diff/swizzle and capture FPS
  terminal-app --version

AGENT / SCRIPT CONTROL:
{agent_usage}",
        agent_usage = agent::AGENT_USAGE
    );
    process::exit(code);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage(2);
    }

    // Metadata & utility subcommands
    match args.iter().map(|s| s.as_str()).collect::<Vec<_>>().as_slice() {
        ["-h"] | ["--help"] | ["help"] => usage(0),
        ["-V"] | ["--version"] | ["version"] => {
            println!("terminal-app {VERSION}");
            return;
        }
        ["--list-apps"] => {
            rex::print_app_list();
            return;
        }
        ["-l"] | ["--list"] => {
            for app in backend::list_apps() {
                println!("{:<30} {}", app.name, app.command);
            }
            return;
        }
        ["doctor"] => process::exit(doctor::run()),
        ["bench"] => process::exit(bench::run()),
        ["rex", "install"] => exit_with(rex::install()),
        ["rex", "uninstall"] => exit_with(rex::uninstall()),
        ["browser", "install"] => match browser::install_chrome() {
            Ok(p) => {
                println!("Installed Chrome at {}", p.display());
                return;
            }
            Err(e) => {
                eprintln!("terminal-app: {e}");
                process::exit(1);
            }
        },
        ["browser", "path"] => match browser::find_chrome() {
            Some(p) => {
                println!("{}", p.display());
                return;
            }
            None => {
                eprintln!("terminal-app: no Chrome/Chromium found (run `terminal-app browser install`)");
                process::exit(1);
            }
        },
        ["skill", "setup"] => exit_with(skill::setup()),
        ["skill", "remove"] => {
            skill::remove();
            return;
        }
        ["skill", "status"] => {
            skill::status();
            return;
        }
        ["skill", "show"] => {
            print!("{}", skill::SKILL_MD);
            return;
        }
        _ => {}
    }

    // Agent IPC subcommands (ls, screenshot, tap, click, move, type, key, scroll, close)
    if let Some(code) = agent::try_run(&args) {
        process::exit(code);
    }

    // Parse `open` options
    let mut fps = 120u32;
    let mut transport = TransportPref::Auto;
    let mut no_hover = false;
    let mut keep_running = false;
    let mut no_virtual_display = false;
    let mut app_mode = false;
    let mut mobile = false;
    let mut window_title = None;
    let mut display_override = None;
    let mut profile_dir = None;
    let mut dpr: Option<f32> = None;
    let mut app_args: Vec<String> = Vec::new();
    let mut positional: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            app_args = args[i + 1..].to_vec();
            break;
        }
        match a {
            "-h" | "--help" => usage(0),
            "open" if positional.is_empty() => {}
            "--no-hover" => no_hover = true,
            "--keep-running" => keep_running = true,
            "--no-virtual-display" => no_virtual_display = true,
            "--app" => app_mode = true,
            "--mobile" => mobile = true,
            "--fps" => {
                i += 1;
                fps = args
                    .get(i)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_else(|| usage(2));
            }
            "--dpr" | "--scale" => {
                i += 1;
                dpr = Some(
                    args.get(i)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or_else(|| usage(2)),
                );
            }
            "--transport" => {
                i += 1;
                transport = match args.get(i).map(|s| s.as_str()) {
                    Some("auto") => TransportPref::Auto,
                    Some("direct") => TransportPref::Direct,
                    Some("shm") => TransportPref::Shm,
                    _ => usage(2),
                };
            }
            "--window" => {
                i += 1;
                window_title = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "--display" => {
                i += 1;
                display_override = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            "--profile" => {
                i += 1;
                profile_dir = Some(args.get(i).cloned().unwrap_or_else(|| usage(2)));
            }
            _ => positional.push(args[i].clone()),
        }
        i += 1;
    }

    if positional.is_empty() {
        usage(2);
    }

    // Convenience: `terminal-app open chrome http://localhost:8000` (URL after app name without `--`)
    let app = if positional.len() >= 2
        && (positional[1].starts_with("http://")
            || positional[1].starts_with("https://")
            || positional[1].starts_with("file://"))
    {
        let mut rest = positional[1..].to_vec();
        rest.extend(app_args);
        app_args = rest;
        positional[0].clone()
    } else {
        positional.join(" ")
    };

    let opts = SessionOptions {
        app,
        app_args,
        fps,
        transport,
        no_hover,
        keep_running,
        no_virtual_display,
        app_mode,
        mobile,
        window_title,
        display_override,
        profile_dir,
        dpr,
    };

    if let Err(e) = session::run(opts) {
        eprintln!("terminal-app: {e}");
        process::exit(1);
    }
}

fn exit_with(res: Result<(), String>) -> ! {
    match res {
        Ok(()) => process::exit(0),
        Err(e) => {
            eprintln!("terminal-app: {e}");
            process::exit(1);
        }
    }
}
