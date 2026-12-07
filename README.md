# terminal-app

Run native **Linux (headless Xvfb/X11)** and **macOS** GUI apps directly inside a terminal pane (**Rex**, **Ghostty**, **kitty**) — locally **or remotely** — with **automatic Retina DPR & mobile/desktop viewport resizing**.

Inspired by [frkcn/terminal-app](https://github.com/frkcn/terminal-app), rebuilt in Rust as a single cross-platform binary.

## Highlights

- **Automatic Mobile / Desktop Responsive Resizing:**
  - Detects the active viewing device's DPR from Rex client metadata (`iPhone` 3x Retina, `iPad`/`MacBook` 2x Retina, 1x monitor) and `TIOCGWINSZ` cell pixel sizes.
  - On **iPhone**, a `1127×2025` px pane automatically scales to a crisp **~376×675 CSS px mobile viewport** so responsive web apps immediately show their mobile layout!
  - Switching to a **MacBook Pro** (or resizing splits / rotating portrait ↔ landscape) seamlessly resizes the live window to desktop or split-width layout with exact cell-aligned Kitty graphics and accurate touch/mouse coordinate mapping.
- **60–120fps Smooth Scrolling & Zero-Copy SIMD Pipeline:**
  - Dedicated 3-stage pipeline: real-time stdin input thread (0 ms lag + mouse-move coalescing + batched X11 flush + smooth scroll acceleration), `poll()`-driven XDamage capture loop, and async `FramePump` render thread with zero-allocation buffer recycling and automatic frame dropping under backpressure.
  - Hardware **AVX2** (x86_64) and **ARM64 NEON** (Apple Silicon) 64-byte dirty-box diff + fused BGRA→RGBA swizzle straight into POSIX `/dev/shm` (`0.11 ms` mobile / `0.38 ms` 2K Retina).
  - 3-tier adaptive Kitty upload: localized cell-aligned tiles (`z=2`), single viewport scroll-strip (`z=1`, skipping Chrome's static toolbar while scrolling!), and zero-copy ping-pong full frames (`z=0`).
  - Native **120Hz ProMotion** on macOS (`CGVirtualDisplay` + `SCStream` + pixel-unit smooth scroll) and `Xvfb -fakescreenfps 120` + Chrome `--enable-smooth-scrolling` on Linux.
- **Headless Linux support (zero X11 dev headers needed):**
  - Spawns a private headless `Xvfb` per pane (`-displayfd`, 4096×4096 virtual canvas, zero race conditions).
  - Built-in lightweight EWMH X11 Window Manager in pure Rust (`x11rb`) with HiDPI `Xft.dpi` / `GDK_SCALE` / `QT_SCALE_FACTOR` / `--force-device-scale-factor`.
  - High-speed **MIT-SHM** pixel capture + **XDamage** event-driven updates.
  - Full mouse (hover, clicks, drags, scroll wheel) and keyboard (Kitty keyboard protocol + xterm fallback + Unicode + bracketed paste) forwarding via **XTEST**.
- **Native macOS support:**
  - Private `CGVirtualDisplay` per pane (8-slot ColorSync identity pool) or `--no-virtual-display`.
  - 60/120fps `ScreenCaptureKit` capture, `AXUIElement` window management, and `CGEventPostToPid` input forwarding.
- **Works locally AND remotely over Rex / SSH:**
  - Auto-probes terminal transport: POSIX shared memory (`t=s`) when supported (including Rex Server streaming to MacBook/iPhone!) and zlib-compressed inline chunks (`t=d,f=32,o=z`) over plain SSH.
- **Frameless Web App Mode (`--app`) & Zero-Sudo Chrome Installer:**
  - `terminal-app browser install` downloads Chrome for Testing locally without `sudo`.
  - `--app` launches Chrome in frameless app mode (hides tabs, address bar, and banners — great on mobile!).

## Quick Start

### Install with Homebrew (macOS & Linux)

```sh
brew install ifharry/tap/terminal-app
```

### Or build from source

```sh
git clone https://github.com/ifharry/terminal-app.git
cd terminal-app
./scripts/install.sh
```

### Optional setup

```sh
# Install Chrome for Testing locally on headless Linux (no sudo)
terminal-app browser install

# Add actions to Rex's command palette (Cmd+Shift+P)
terminal-app rex install

# Verify setup
terminal-app doctor
```

## Usage

```sh
# Open a URL in Chrome inside this pane (auto-adapts to mobile on iPhone, desktop on MacBook)
terminal-app open chrome http://localhost:8787
terminal-app open --app chrome http://localhost:8787   # frameless web app mode!

# Open in a new Rex split pane right beside your shell
rex split -b "$REX_BLOCK" --split=right -- terminal-app open chrome http://localhost:8787

# Override DPR or force mobile viewport
terminal-app open --mobile chrome http://localhost:8787
terminal-app open --dpr 2 chrome http://localhost:8787

# Open desktop apps
terminal-app open Calculator
terminal-app open firefox -- https://example.com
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
