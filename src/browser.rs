//! Chrome / Chromium locator and zero-sudo `Chrome for Testing` installer.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CFT_MANIFEST_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

pub fn managed_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    #[cfg(target_os = "macos")]
    {
        home.join("Library/Application Support/terminal-app/chrome")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".local/share/terminal-app/chrome")
    }
}

pub fn find_chrome() -> Option<PathBuf> {
    if let Some(env_bin) = std::env::var_os("TERMINAL_APP_CHROME") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }

    // Check managed Chrome for Testing first on Linux or fallback on macOS
    if let Some(p) = find_managed_chrome() {
        return Some(p);
    }

    #[cfg(target_os = "macos")]
    {
        for p in [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ] {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        for name in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "brave-browser",
        ] {
            if let Some(p) = find_in_path(name) {
                return Some(p);
            }
        }
        // Check Playwright / Puppeteer caches if present
        if let Some(home) = std::env::var_os("HOME") {
            let pw = PathBuf::from(home).join(".cache/ms-playwright");
            if let Some(p) = find_binary_recursive(&pw, "chrome", 4) {
                return Some(p);
            }
        }
    }

    None
}

fn find_managed_chrome() -> Option<PathBuf> {
    let base = managed_dir();
    if !base.exists() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        find_binary_recursive(&base, "Google Chrome for Testing", 6)
    }
    #[cfg(not(target_os = "macos"))]
    {
        find_binary_recursive(&base, "chrome", 4)
    }
}

fn find_binary_recursive(dir: &Path, filename: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 || !dir.is_dir() {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some(filename) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_binary_recursive(&path, filename, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn cft_platform() -> Result<&'static str, String> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Ok("linux64")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok("mac-arm64")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Ok("mac-x64")
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    {
        Err(format!(
            "Chrome for Testing automatic download is not available for {}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    }
}

pub fn install_chrome() -> Result<PathBuf, String> {
    let platform = cft_platform()?;
    eprintln!("Fetching Chrome for Testing release manifest ({platform})...");

    let out = Command::new("curl")
        .args(["-fsSL", CFT_MANIFEST_URL])
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "curl failed fetching Chrome manifest: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let manifest: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("invalid Chrome manifest JSON: {e}"))?;
    let version = manifest["channels"]["Stable"]["version"]
        .as_str()
        .unwrap_or("stable");
    let downloads = manifest["channels"]["Stable"]["downloads"]["chrome"]
        .as_array()
        .ok_or("missing chrome downloads in manifest")?;

    let url = downloads
        .iter()
        .find(|d| d["platform"].as_str() == Some(platform))
        .and_then(|d| d["url"].as_str())
        .ok_or_else(|| format!("no Chrome download found for platform {platform}"))?;

    let dir = managed_dir();
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).map_err(|e| format!("create dir {}: {e}", dir.display()))?;

    let zip_path = dir.join("chrome.zip");
    eprintln!("Downloading Chrome {version} from {url}...");
    let status = Command::new("curl")
        .args(["-fSL", "--progress-bar", "-o"])
        .arg(&zip_path)
        .arg(url)
        .status()
        .map_err(|e| format!("curl download failed: {e}"))?;
    if !status.success() {
        return Err("Chrome download failed".into());
    }

    eprintln!("Extracting into {}...", dir.display());
    let unzip_ok = if find_in_path("unzip").is_some() {
        Command::new("unzip")
            .args(["-q", "-o"])
            .arg(&zip_path)
            .arg("-d")
            .arg(&dir)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else if find_in_path("python3").is_some() {
        Command::new("python3")
            .args([
                "-c",
                "import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])",
            ])
            .arg(&zip_path)
            .arg(&dir)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        return Err("neither unzip nor python3 found to extract Chrome archive".into());
    };

    let _ = fs::remove_file(&zip_path);
    if !unzip_ok {
        return Err("failed to extract Chrome archive".into());
    }

    let bin = find_managed_chrome()
        .ok_or_else(|| format!("extracted archive in {} but couldn't locate chrome binary", dir.display()))?;

    // Ensure executable permissions (python zipfile doesn't always preserve +x)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&bin) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = fs::set_permissions(&bin, perms);
        }
        // Also chmod chrome_crashpad_handler / chrome-wrapper if present
        if let Some(parent) = bin.parent() {
            for helper in ["chrome_crashpad_handler", "chrome_sandbox", "chrome-wrapper", "xdg-mime", "xdg-settings"] {
                let hp = parent.join(helper);
                if hp.is_file() {
                    if let Ok(meta) = fs::metadata(&hp) {
                        let mut perms = meta.permissions();
                        perms.set_mode(0o755);
                        let _ = fs::set_permissions(&hp, perms);
                    }
                }
            }
        }
    }

    Ok(bin)
}
