//! `terminal-app rex install|uninstall`: adds command palette actions to Rex
//! via `~/.config/rex/terminal-app.lua`. Works on both Linux and macOS!

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::backend;

fn config_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".config/rex")
}

fn plugin_file() -> PathBuf {
    config_dir().join("terminal-app.lua")
}

fn init_file() -> PathBuf {
    config_dir().join("init.lua")
}

fn load_line() -> String {
    format!(
        "dofile(\"{}\") -- terminal-app: Rex actions (terminal-app rex uninstall removes this line)",
        plugin_file().display()
    )
}

pub fn install() -> Result<(), String> {
    let bin = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "terminal-app".to_string());

    let dir = config_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    fs::write(plugin_file(), lua_source(&bin)).map_err(|e| format!("write plugin: {e}"))?;

    let init = init_file();
    let mut content = fs::read_to_string(&init).unwrap_or_default();
    let line = load_line();
    if !content.contains(&line) {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&line);
        content.push('\n');
        fs::write(&init, content).map_err(|e| format!("write init.lua: {e}"))?;
    }

    reload_rex();
    println!(
        "Added to Rex's command palette (cmd+shift+p):\n  Terminal App: Open App in a Pane…\n  Terminal App: Open URL in Chrome Pane…\n  Terminal App: Open URL in Frameless Web App Pane…\nRemove with: terminal-app rex uninstall"
    );
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    let init = init_file();
    let line = load_line();
    if let Ok(mut content) = fs::read_to_string(&init) {
        if content.contains(&line) {
            content = content
                .replace(&format!("{line}\n"), "")
                .replace(&line, "");
            fs::write(&init, content).map_err(|e| format!("write init.lua: {e}"))?;
        }
    }
    let _ = fs::remove_file(plugin_file());
    reload_rex();
    println!("Removed terminal-app from Rex.");
    Ok(())
}

pub fn print_app_list() {
    for app in backend::list_apps() {
        println!("{}", app.name);
    }
}

fn reload_rex() {
    let _ = Command::new("rex")
        .args(["config", "reload"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn lua_source(binary: &str) -> String {
    format!(
        r#"-- terminal-app for Rex: run headless Linux or native macOS apps inside a Rex pane.
-- Written by `terminal-app rex install`. Remove with `terminal-app rex uninstall`.

local TA = "{binary}"
local SHELL = "com.superlogical.terminal.shell"

local function answer(r)
  if type(r) == "string" then return r end
  if type(r) ~= "table" or r.cancelled then return nil end
  if r.ids then return r.ids[1] end
  if r.text then return r.text end
  if r.id then return r.id end
  return r[1]
end

local function open_in_pane(ctx, args, label)
  local argv = {{ TA, "open" }}
  for _, a in ipairs(args) do argv[#argv + 1] = a end
  return rex.call("session.new_split", {{
    session_id = ctx.session_id,
    anchor_id = ctx.block_id,
    direction = "horizontal",
    side = "after",
    focus = true,
    layout = {{ block = {{ flavor = SHELL, label = label, options = {{
      command = argv,
      exit = {{ on_completion = true }},
    }} }} }},
  }})
end

local function apps()
  local r = rex.exec{{ TA, "--list-apps" }}
  local items = {{}}
  for name in (r.stdout or ""):gmatch("[^\n]+") do
    local low = name:lower()
    local icon = "terminal"
    if low:find("chrome") or low:find("firefox") or low:find("safari") or low:find("brave") or low:find("arc") then
      icon = "globe"
    elseif low:find("code") or low:find("xcode") or low:find("cursor") or low:find("zed") then
      icon = "code"
    end
    items[#items + 1] = {{ id = name, title = name, icon = icon }}
  end
  return items
end

rex.action{{
  name = "terminal_app_open",
  title = "Terminal App: Open App in a Pane…",
  run = function(ctx)
    local app = answer(rex.ui.pick{{
      title = "Open which app in a pane?",
      confirm = "Open",
      items = apps(),
    }})
    if app then open_in_pane(ctx, {{ app }}, app) end
  end,
}}

rex.action{{
  name = "terminal_app_open_url",
  title = "Terminal App: Open URL in Chrome Pane…",
  run = function(ctx)
    local url = answer(rex.ui.input{{
      title = "URL to open in Chrome pane",
      placeholder = "http://localhost:8000",
    }})
    if url and url ~= "" then
      if not url:match("^https?://") and not url:match("^file://") then
        url = "http://" .. url
      end
      open_in_pane(ctx, {{ "chrome", "--", url }}, "Chrome")
    end
  end,
}}

rex.action{{
  name = "terminal_app_open_webapp",
  title = "Terminal App: Open URL in Frameless Web App Pane…",
  run = function(ctx)
    local url = answer(rex.ui.input{{
      title = "URL to open in frameless Chrome app pane",
      placeholder = "http://localhost:8000",
    }})
    if url and url ~= "" then
      if not url:match("^https?://") and not url:match("^file://") then
        url = "http://" .. url
      end
      open_in_pane(ctx, {{ "--app", "chrome", "--", url }}, "Web App")
    end
  end,
}}
"#
    )
}
