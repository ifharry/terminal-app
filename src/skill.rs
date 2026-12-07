//! `terminal-app skill setup|show|status|remove`: installs an agent skill guide
//! so coding agents know how to launch and drive GUI apps inside Rex/terminal panes.

use std::fs;
use std::path::PathBuf;

pub const SKILL_MD: &str = r#"---
name: terminal-app
description: Launch and control Linux (headless Xvfb) and macOS GUI apps (Chrome, Firefox, Calculator, desktop apps) inside a terminal pane (Rex, Ghostty, kitty).
---

# terminal-app

Run a GUI application inside a terminal pane over Kitty graphics (works locally AND remotely over Rex/SSH).

## Open an app in a Rex split pane

```sh
# Open a URL in Chrome inside a new Rex split pane:
rex split -b "$REX_BLOCK" --split=right -- terminal-app open chrome -- http://localhost:8000

# Open a local app:
rex split -b "$REX_BLOCK" --split=right -- terminal-app open Calculator
```

## Drive a running pane from the CLI

```sh
terminal-app ls --json
terminal-app screenshot /tmp/pane.png
terminal-app tap 200 150
terminal-app type "hello world"
terminal-app key ctrl+l
terminal-app scroll down 5
terminal-app close
```

Use `--pane NAME|BLOCK|PID` when more than one pane is running.
"#;

fn skill_paths() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    vec![
        home.join(".agents/skills/terminal-app/SKILL.md"),
        home.join(".claude/skills/terminal-app/SKILL.md"),
    ]
}

pub fn setup() -> Result<(), String> {
    for p in skill_paths() {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&p, SKILL_MD).map_err(|e| format!("write {}: {e}", p.display()))?;
        println!("Installed {}", p.display());
    }
    Ok(())
}

pub fn remove() {
    for p in skill_paths() {
        let _ = fs::remove_file(&p);
        if let Some(parent) = p.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
    println!("Removed terminal-app skill files.");
}

pub fn status() {
    for p in skill_paths() {
        println!(
            "{}: {}",
            p.display(),
            if p.exists() { "installed" } else { "not installed" }
        );
    }
}
