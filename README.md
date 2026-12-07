# terminal-app

Run native **Linux (headless Xvfb/X11)** and **macOS** GUI apps directly inside a terminal pane (**Rex**, **Ghostty**, **kitty**) — locally **or remotely** (e.g., view headless Linux Chrome or desktop apps on your MacBook or iPhone over Rex!).

Inspired by [frkcn/terminal-app](https://github.com/frkcn/terminal-app), rebuilt in Rust as a single cross-platform binary with full headless Linux support and remote-friendly Kitty graphics streaming.

## Highlights

- **Headless Linux support (zero X11 dev headers needed):**
  - Spawns a private headless `Xvfb` per pane (`-displayfd`, zero race conditions).
  - Built-in lightweight EWMH X11 Window Manager in pure Rust (`x11rb`) — automatically sizes app windows to fill the pane, centers/clamps dialogs, and resizes live on `SIGWINCH` (splits, zoom, unzoom).
  - High-speed **MIT-SHM** pixel capture + **XDamage** event-driven updates (near-zero idle CPU).
  - Full mouse (hover, clicks, drags, scroll wheel) and keyboard (Kitty keyboard protocol + xterm fallback + Unicode + bracketed paste) forwarding via **XTEST**.
- **Native macOS support:**
  - Private `CGVirtualDisplay` per pane (with 8-slot ColorSync identity pool) or `--no-virtual-display`.
  - 60/120fps `ScreenCaptureKit` capture, `AXUIElement` window management, and `CGEventPostToPid` input forwarding.
- **Works locally AND remotely over Rex / SSH:**
  - Automatically probes the terminal: uses zero-copy POSIX shared memory (`t=s`) locally, and automatically switches to zlib-compressed inline Kitty graphics (`t=d,f=32,o=z`) with cell-aligned dirty-tile diffing over remote Rex (MacBook/iPhone) or SSH!
- **One-command headless Chrome installer (no sudo):**
  - `terminal-app browser install` downloads Chrome for Testing locally so you can run `terminal-app open chrome http://localhost:8000` on any headless Linux box.
- **Agent & scripting IPC (`ls`, `screenshot`, `tap`, `type`, `key`, `scroll`, `close`)** + **Rex command palette plugin (`terminal-app rex install`)**.

## Quick Start

```sh
# Build & install to ~/.local/bin/terminal-app
./scripts/install.sh

# Optional: install Chrome for Testing locally on Linux (no sudo required)
terminal-app browser install

# Optional: add actions to Rex's command palette (Cmd+Shift+P)
terminal-app rex install

# Verify setup
terminal-app doctor
```

## Usage

```sh
# Open a URL in Chrome inside this pane
terminal-app open chrome http://localhost:8000
terminal-app open http://localhost:8000

# Open Chrome in a new Rex split pane right next to your shell
rex split -b "$REX_BLOCK" --split=right -- terminal-app open chrome http://localhost:8000

# Open desktop apps
terminal-app open Calculator
terminal-app open firefox -- https://example.com
terminal-app open "Visual Studio Code" -- .
```

### Controls inside a pane

- **`Ctrl+Q`** — close the pane and exit cleanly
- **`Ctrl+Esc`** — pause / resume keyboard and mouse forwarding

### Agent / CLI automation

```sh
terminal-app ls --json
terminal-app screenshot /tmp/page.png
terminal-app tap 200 140
terminal-app type "hello world"
terminal-app key ctrl+l
terminal-app scroll down 5
terminal-app close
```

## Requirements

- **Terminal:** Rex, Ghostty, or kitty (any terminal supporting the Kitty Graphics Protocol)
- **Linux:** `Xvfb` (`sudo apt install xvfb`). No X11 `-dev` headers needed to build!
- **macOS:** macOS 14+ with Accessibility & Screen Recording permissions for your terminal app.

## License

MIT
