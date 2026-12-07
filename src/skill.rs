//! `terminal-app skill setup|show|status|remove`: installs the agent skill guide
//! so coding agents (Antigravity, Claude Code, Codex, etc.) know how to launch
//! and drive GUI apps inside Rex / Ghostty / kitty panes.

use std::fs;
use std::path::PathBuf;

pub const SKILL_MD: &str = include_str!("../skills/terminal-app/SKILL.md");

fn skill_paths() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let mut paths = vec![
        home.join(".agents/skills/terminal-app/SKILL.md"),
        home.join(".claude/skills/terminal-app/SKILL.md"),
    ];
    if home.join(".codex").is_dir() {
        paths.push(home.join(".codex/skills/terminal-app/SKILL.md"));
    }
    if home.join(".config/opencode").is_dir() {
        paths.push(home.join(".config/opencode/skills/terminal-app/SKILL.md"));
    }
    paths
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
