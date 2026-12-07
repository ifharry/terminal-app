# terminal-app

Run native **Linux (headless Xvfb/X11)** and **macOS** GUI apps directly inside a terminal pane (**Rex**, **Ghostty**, **kitty**) — locally **or remotely** — with **60–120fps smooth scrolling** and **automatic mobile/desktop Retina DPR resizing**.

Inspired by [frkcn/terminal-app](https://github.com/frkcn/terminal-app), rebuilt in Rust as a single cross-platform binary for both Linux and macOS.

## Highlights

- **Automatic Mobile & Desktop Responsive Resizing:**
  - Detects the active viewing device's DPR from Rex client metadata (`iPhone` 3x Retina, `iPad` / `MacBook` 2x Retina, 1x desktop) and `TIOCGWINSZ` cell pixel sizes.
  - On **iPhone**, a `1127×2025` px pane automatically scales to a crisp **~368×675 CSS px mobile viewport** so responsive web apps immediately show their mobile layout.
  - Switching to a **MacBook Pro** (or resizing splits / rotating portrait ↔ landscape) resizes the window live with exact cell-aligned Kitty graphics and accurate touch/mouse coordinate mapping.
- **60–120fps Smooth Scrolling & Zero-Copy SIMD Pipeline:**
  - Dedicated 3-stage pipeline: real-time stdin input thread (0 ms lag + mouse-move coalescing + batched X11 flush + smooth scroll acceleration), `poll()`-driven XDamage capture loop, and async `FramePump` render thread with zero-allocation buffer recycling and automatic frame dropping under backpressure.
  - Hardware **AVX2** (x86_64) and **ARM64 NEON** (Apple Silicon) 64-byte dirty-box diff + fused BGRA→RGBA swizzle straight into POSIX `/dev/shm` (`0.11 ms` mobile / `0.38 ms` 2K Retina).
  - 3-tier adaptive Kitty upload: localized cell-aligned tiles (`z=2`), a viewport scroll-strip (`z=1`, skipping Chrome's static toolbar while scrolling), and zero-copy ping-pong full frames (`z=0`).
  - Native **120Hz ProMotion** on macOS (`CGVirtualDisplay` + `SCStream` + pixel-unit smooth scroll) and `Xvfb -fakescreenfps 120` + Chrome `--enable-smooth-scrolling` on Linux.
- **Headless Linux support (zero X11 `-dev` headers needed):**
  - Spawns a private headless `Xvfb` per pane (`-displayfd`, `4096×4096` virtual canvas, zero race conditions).
  - Built-in lightweight EWMH X11 Window Manager in pure Rust (`x11rb`) with HiDPI `Xft.dpi`, `GDK_SCALE`, `QT_SCALE_FACTOR`, and Chrome `--force-device-scale-factor`.
  - Full mouse (hover, clicks, drags, scroll wheel) and keyboard (Kitty keyboard protocol + xterm fallback + Unicode + bracketed paste) forwarding via **XTEST**.
- **Native macOS support:**
  - Private `CGVirtualDisplay` per pane (8-slot ColorSync identity pool) or `--no-virtual-display`.
  - 60/120fps `ScreenCaptureKit` capture, `AXUIElement` window management, and `CGEventPostToPid` input forwarding.
- **Works locally AND remotely over Rex / SSH:**
  - Auto-probes terminal transport: uses zero-copy POSIX shared memory (`t=s`) when supported (including Rex Server streaming to MacBook/iPhone!) and automatically falls back to RGB24 + zlib inline chunks (`t=d,f=24,o=z`) over plain SSH.
- **Rex Integration & Agent Automation:**
  - Emits `OSC 7501` Program Status (`app=chrome`, `firefox`, `vscode`, etc.) and syncs live GUI window/tab titles into `OSC 0`.
  - Built-in Unix-socket IPC (`ls`, `screenshot`, `tap`, `move`, `type`, `key`, `scroll`, `close`) plus an installable agent skill (`skills/terminal-app/SKILL.md`).

---

## Installation

### 1. Install the binary

#### Option A: Homebrew (macOS Apple Silicon, macOS Intel, & Linux x86_64)

```sh
brew install ifharry/tap/terminal-app
```

To upgrade later:

```sh
brew upgrade ifharry/tap/terminal-app
```

#### Option B: Prebuilt release tarballs (GitHub Releases)

Download the latest archive for your platform from [GitHub Releases](https://github.com/ifharry/terminal-app/releases), extract `terminal-app`, and put it on your `PATH` (e.g. `~/.local/bin/terminal-app`).

#### Option C: Build from source (requires Rust 1.75+)

```sh
git clone https://github.com/ifharry/terminal-app.git
cd terminal-app
./scripts/install.sh
```

`./scripts/install.sh` builds a release binary and atomically installs it to `~/.local/bin/terminal-app` (override with `TERMINAL_APP_INSTALL_DIR=/some/dir`). No X11 `-dev` headers are required on Linux.

---

### 2. Platform prerequisites

#### Linux (headless server or desktop)

1. **Install `Xvfb`:**
   ```sh
   # Ubuntu / Debian
   sudo apt update && sudo apt install -y xvfb

   # Fedora / RHEL
   sudo dnf install -y xorg-x11-server-Xvfb

   # Arch
   sudo pacman -S xorg-server-xvfb
   ```
2. **Install Chrome (optional, zero-sudo):**
   If Chrome or Chromium isn't installed on your Linux box, `terminal-app` can download **Chrome for Testing** into `~/.local/share/terminal-app/chrome` without `sudo`:
   ```sh
   terminal-app browser install
   ```
   (System `google-chrome`, `chromium`, or `firefox` also work automatically if already installed.)

#### macOS (macOS 14+ Sonoma / Sequoia)

Grant your host terminal app (**Rex Server**, **Ghostty**, or **kitty**) both permissions in **System Settings → Privacy & Security**:
- **Accessibility** (window sizing & input)
- **Screen Recording** (ScreenCaptureKit capture)

---

### 3. Optional integrations (recommended)

#### Rex Command Palette (`Cmd+Shift+P`)

Adds **Terminal App: Open App in a Pane…**, **Terminal App: Open URL in Chrome Pane…**, and **Terminal App: Open URL in Frameless Web App Pane…** to Rex:

```sh
terminal-app rex install
# Remove later with: terminal-app rex uninstall
```

#### Agent Skill (Antigravity, Claude Code, Codex, etc.)

Teaches coding agents how to launch local web servers in Chrome inside Rex panes and drive/verify them via screenshots, taps, typing, and scrolling:

```sh
terminal-app skill setup
terminal-app skill status
```

The skill file also lives in this repo at [`skills/terminal-app/SKILL.md`](skills/terminal-app/SKILL.md) (so it can be installed directly by skill managers or copied manually).

#### Verify your setup

```sh
terminal-app doctor
terminal-app bench
```

---

## Usage

### Opening apps & URLs

```sh
# Open a URL in Chrome inside the current pane (auto-adapts to mobile on iPhone, desktop on MacBook)
terminal-app open chrome http://localhost:8787
terminal-app open http://localhost:8787

# Frameless web-app mode (hides tabs, URL bar, and banners — great on mobile!)
terminal-app open --app chrome http://localhost:8787

# Open Chrome in a Rex split pane right beside your shell
rex split -b "$REX_BLOCK" --split=right --label Chrome -- \
  terminal-app open chrome http://localhost:8787

# Override DPR, FPS, or force mobile layout
terminal-app open --mobile chrome http://localhost:8787
terminal-app open --dpr 2 --fps 120 chrome http://localhost:8787

# Open desktop apps
terminal-app open Calculator
terminal-app open firefox -- https://example.com
terminal-app open "Visual Studio Code" -- .

# List detected apps
terminal-app --list
```

### Controls inside a pane

- **`Ctrl+Q`** — close the pane and shut down the app cleanly
- **`Ctrl+Esc`** — pause / resume keyboard and mouse forwarding

### Agent & CLI automation

```sh
terminal-app ls --json                        # list running panes + viewport/DPR metadata
terminal-app screenshot /tmp/page.png         # capture PNG screenshot
terminal-app tap 200 140                      # click at pixel coordinates (alias: click)
terminal-app tap 200 140 --button right       # right-click
terminal-app move 300 200                     # move cursor / hover
terminal-app type "hello world"               # type text
terminal-app key ctrl+l                       # send key chord (ctrl+l, cmd+r, return, esc, f5...)
terminal-app scroll down 5                    # scroll up|down|left|right [steps]
terminal-app close                            # close the running pane
```

Pass `--pane NAME|BLOCK|PID` before the subcommand when multiple panes are open.

---

## Demo server

Try the bundled responsive 60–120fps demo page:

```sh
python3 examples/demo_server.py 8787 &
rex split -b "$REX_BLOCK" --split=right --label Chrome -- \
  terminal-app open chrome http://127.0.0.1:8787
```

## Debugging & logs

```sh
TERMINAL_APP_DEBUG=1 terminal-app open chrome http://localhost:8787
# Linux log:
tail -f ~/.local/state/terminal-app/terminal-app.log
# macOS log:
tail -f ~/Library/Logs/terminal-app.log
```

## License

MIT
