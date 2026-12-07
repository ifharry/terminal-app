//! Simulator/agent CLI and Unix domain socket IPC for controlling running panes:
//! `ls`, `screenshot`, `tap`/`click`, `move`, `type`, `key`, `scroll`, `close`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::input::{KeyCode, Modifiers};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaneMeta {
    pub pid: u32,
    pub app_pid: u32,
    pub app: String,
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub logical_width: u32,
    #[serde(default)]
    pub logical_height: u32,
    #[serde(default)]
    pub dpr: f32,
    pub display: String,
    pub block: Option<String>,
    pub socket: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AgentRequest {
    Screenshot { path: String },
    Tap { x: i32, y: i32, button: String },
    Move { x: i32, y: i32 },
    Type { text: String },
    Key { spec: String },
    Scroll { direction: String, steps: u32, x: Option<i32>, y: Option<i32> },
    Close,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentResponse {
    pub ok: bool,
    pub message: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub fn registry_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    #[cfg(target_os = "macos")]
    {
        home.join("Library/Caches/terminal-app/panes")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".cache/terminal-app/panes")
    }
}

pub struct PaneServer {
    meta_path: PathBuf,
    sock_path: PathBuf,
    listener: UnixListener,
}

impl PaneServer {
    pub fn bind(mut meta: PaneMeta) -> Result<Self, String> {
        let dir = registry_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("create registry dir: {e}"))?;

        let pid = std::process::id();
        let sock_path = dir.join(format!("{pid}.sock"));
        let meta_path = dir.join(format!("{pid}.json"));
        let _ = fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;

        meta.pid = pid;
        meta.socket = sock_path.display().to_string();
        if let Ok(json) = serde_json::to_string_pretty(&meta) {
            let _ = fs::write(&meta_path, json);
        }

        Ok(Self {
            meta_path,
            sock_path,
            listener,
        })
    }

    pub fn poll_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    pub fn update_viewport(&self, width: u32, height: u32, logical_width: u32, logical_height: u32, dpr: f32) {
        if let Ok(raw) = fs::read_to_string(&self.meta_path) {
            if let Ok(mut meta) = serde_json::from_str::<PaneMeta>(&raw) {
                meta.width = width;
                meta.height = height;
                meta.logical_width = logical_width;
                meta.logical_height = logical_height;
                meta.dpr = dpr;
                if let Ok(json) = serde_json::to_string_pretty(&meta) {
                    let _ = fs::write(&self.meta_path, json);
                }
            }
        }
    }

    pub fn poll_request(&self) -> Option<(AgentRequest, UnixStream)> {
        let (stream, _) = self.listener.accept().ok()?;
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let req: AgentRequest = serde_json::from_str(line.trim()).ok()?;
        Some((req, stream))
    }

    pub fn reply(mut stream: UnixStream, resp: AgentResponse) {
        if let Ok(json) = serde_json::to_string(&resp) {
            let _ = writeln!(stream, "{json}");
            let _ = stream.flush();
        }
    }
}

impl Drop for PaneServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.meta_path);
        let _ = fs::remove_file(&self.sock_path);
    }
}

pub fn list_panes() -> Vec<PaneMeta> {
    let dir = registry_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut panes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<PaneMeta>(&raw) else {
            continue;
        };
        let alive = unsafe { libc::kill(meta.pid as libc::pid_t, 0) == 0 };
        if !alive {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&meta.socket);
            continue;
        }
        panes.push(meta);
    }
    panes.sort_by_key(|p| p.pid);
    panes
}

fn select_pane(sel: Option<&str>) -> Result<PaneMeta, String> {
    let panes = list_panes();
    if panes.is_empty() {
        return Err("no panes running an app; start one with `terminal-app open <app>`".into());
    }
    let Some(sel) = sel else {
        return Ok(panes.into_iter().last().unwrap());
    };
    panes
        .into_iter()
        .find(|p| {
            p.block.as_deref() == Some(sel)
                || p.pid.to_string() == sel
                || p.app_pid.to_string() == sel
                || p.app.eq_ignore_ascii_case(sel)
        })
        .ok_or_else(|| format!("no pane matching \"{sel}\" (see `terminal-app ls`)"))
}

fn send_request(pane: &PaneMeta, req: &AgentRequest) -> Result<AgentResponse, String> {
    let mut stream = UnixStream::connect(&pane.socket)
        .map_err(|e| format!("failed to connect to pane {}: {e}", pane.pid))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    writeln!(stream, "{line}").map_err(|e| format!("send failed: {e}"))?;
    stream.flush().map_err(|e| format!("flush failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("pane didn't answer: {e}"))?;
    let resp: AgentResponse =
        serde_json::from_str(resp_line.trim()).map_err(|e| format!("invalid reply: {e}"))?;
    if !resp.ok {
        return Err(resp.message.unwrap_or_else(|| "command failed".into()));
    }
    Ok(resp)
}

pub const AGENT_USAGE: &str = "\
  terminal-app ls [--json]                      list running panes
  terminal-app screenshot [FILE.png]            capture PNG screenshot of the pane
  terminal-app tap X Y [--button left|right]    click at pixel coordinates (alias: click)
  terminal-app move X Y                         move mouse cursor to X Y
  terminal-app type TEXT                        type text into the app
  terminal-app key SPEC                         send key chord (e.g. ctrl+l, return, esc, f5)
  terminal-app scroll up|down|left|right [N]    scroll the window
  terminal-app close                            close the running pane
    --pane NAME|BLOCK|PID                       target a specific pane";

/// Attempts to handle an agent subcommand. Returns `Some(exit_code)` if matched.
pub fn try_run(args: &[String]) -> Option<i32> {
    let mut filtered = Vec::new();
    let mut pane_sel: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pane" && i + 1 < args.len() {
            pane_sel = Some(args[i + 1].clone());
            i += 2;
        } else {
            filtered.push(args[i].clone());
            i += 1;
        }
    }

    let cmd = filtered.first()?.as_str();
    if !matches!(
        cmd,
        "ls" | "screenshot" | "tap" | "click" | "move" | "type" | "key" | "scroll" | "close"
    ) {
        return None;
    }

    let rest = &filtered[1..];
    match run_inner(cmd, rest, pane_sel.as_deref()) {
        Ok(()) => Some(0),
        Err(e) => {
            eprintln!("terminal-app: {e}");
            Some(1)
        }
    }
}

fn run_inner(cmd: &str, rest: &[String], pane_sel: Option<&str>) -> Result<(), String> {
    if cmd == "ls" {
        let panes = list_panes();
        if rest.iter().any(|a| a == "--json") {
            println!("{}", serde_json::to_string_pretty(&panes).unwrap_or_else(|_| "[]".into()));
            return Ok(());
        }
        if panes.is_empty() {
            println!("no panes running an app");
            return Ok(());
        }
        for p in panes {
            println!(
                "{}\tpid {}\t{}x{}px ({}x{} @ {:.1}x)\t{}\t{}",
                p.app,
                p.pid,
                p.width,
                p.height,
                p.logical_width,
                p.logical_height,
                p.dpr,
                p.display,
                p.block.unwrap_or_default()
            );
        }
        return Ok(());
    }

    let pane = select_pane(pane_sel)?;

    match cmd {
        "screenshot" => {
            let path = rest.first().cloned().unwrap_or_else(|| {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let safe_name = pane.app.replace(' ', "-").to_lowercase();
                std::env::temp_dir()
                    .join(format!("terminal-app-{safe_name}-{ts}.png"))
                    .display()
                    .to_string()
            });
            let resp = send_request(&pane, &AgentRequest::Screenshot { path: path.clone() })?;
            println!(
                "{}\t{}x{} px",
                path,
                resp.width.unwrap_or(pane.width),
                resp.height.unwrap_or(pane.height)
            );
        }
        "tap" | "click" => {
            if rest.len() < 2 {
                return Err("usage: terminal-app tap X Y [--button left|middle|right]".into());
            }
            let x: i32 = rest[0].parse().map_err(|_| "invalid X coordinate")?;
            let y: i32 = rest[1].parse().map_err(|_| "invalid Y coordinate")?;
            let mut button = "left".to_string();
            if let Some(pos) = rest.iter().position(|a| a == "--button") {
                if let Some(b) = rest.get(pos + 1) {
                    button = b.clone();
                }
            }
            send_request(&pane, &AgentRequest::Tap { x, y, button })?;
        }
        "move" => {
            if rest.len() < 2 {
                return Err("usage: terminal-app move X Y".into());
            }
            let x: i32 = rest[0].parse().map_err(|_| "invalid X coordinate")?;
            let y: i32 = rest[1].parse().map_err(|_| "invalid Y coordinate")?;
            send_request(&pane, &AgentRequest::Move { x, y })?;
        }
        "type" => {
            if rest.is_empty() {
                return Err("usage: terminal-app type TEXT".into());
            }
            send_request(
                &pane,
                &AgentRequest::Type {
                    text: rest.join(" "),
                },
            )?;
        }
        "key" => {
            let spec = rest
                .first()
                .ok_or("usage: terminal-app key SPEC (e.g. ctrl+l, return, esc)")?
                .clone();
            send_request(&pane, &AgentRequest::Key { spec })?;
        }
        "scroll" => {
            let direction = rest.first().cloned().unwrap_or_else(|| "down".into());
            let steps = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(3);
            send_request(
                &pane,
                &AgentRequest::Scroll {
                    direction,
                    steps,
                    x: None,
                    y: None,
                },
            )?;
        }
        "close" => {
            send_request(&pane, &AgentRequest::Close)?;
        }
        _ => {}
    }
    Ok(())
}

/// Parses a human-readable key spec like `"ctrl+l"`, `"cmd+shift+r"`, `"return"`, `"f5"`.
pub fn parse_key_spec(spec: &str) -> Result<(KeyCode, Modifiers), String> {
    let parts: Vec<String> = spec
        .split('+')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let Some(last) = parts.last() else {
        return Err("empty key spec".into());
    };
    let mut mods = Modifiers::default();
    for m in &parts[..parts.len() - 1] {
        match m.as_str() {
            "shift" => mods.shift = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "opt" | "option" => mods.alt = true,
            "cmd" | "command" | "super" | "meta" => mods.super_key = true,
            other => return Err(format!("unknown modifier \"{other}\"")),
        }
    }
    let code = match last.as_str() {
        "return" | "enter" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "space" => KeyCode::Char(' '),
        "backspace" | "bs" => KeyCode::Backspace,
        "delete" | "del" | "forwarddelete" => KeyCode::Delete,
        "esc" | "escape" => KeyCode::Escape,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "insert" | "ins" => KeyCode::Insert,
        "f1" => KeyCode::F(1),
        "f2" => KeyCode::F(2),
        "f3" => KeyCode::F(3),
        "f4" => KeyCode::F(4),
        "f5" => KeyCode::F(5),
        "f6" => KeyCode::F(6),
        "f7" => KeyCode::F(7),
        "f8" => KeyCode::F(8),
        "f9" => KeyCode::F(9),
        "f10" => KeyCode::F(10),
        "f11" => KeyCode::F(11),
        "f12" => KeyCode::F(12),
        s if s.chars().count() == 1 => KeyCode::Char(s.chars().next().unwrap()),
        other => return Err(format!("unknown key \"{other}\"")),
    };
    Ok((code, mods))
}

pub fn write_rgba_png(path: &str, rgba: &[u8], width: u32, height: u32) -> Result<(), String> {
    let file = fs::File::create(path).map_err(|e| format!("create {path}: {e}"))?;
    let w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("png header: {e}"))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("png write: {e}"))?;
    Ok(())
}
