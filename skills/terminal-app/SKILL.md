---
name: terminal-app
description: Launch, view, and drive Linux (headless Xvfb) and macOS GUI apps (Chrome, web apps, Firefox, Calculator, desktop apps) inside a terminal pane (Rex, Ghostty, kitty).
---

# terminal-app

Use `terminal-app` to open real GUI applications—especially Chrome pointing at a local dev server or web app—directly inside a terminal pane (**Rex**, **Ghostty**, or **kitty**) so the user can see and interact with them live on macOS, Linux, or remotely on iPhone/Mac via Rex, and so you can inspect screenshots and drive the UI from the CLI.

## 1. Verify availability first

```sh
which terminal-app || echo "not installed"
terminal-app doctor
```

If `terminal-app` is missing, tell the user or install via Homebrew:

```sh
brew install ifharry/tap/terminal-app
```

On headless Linux, if `doctor` reports no Chrome/Chromium, install Chrome for Testing (no `sudo` required):

```sh
terminal-app browser install
```

## 2. Open a web app or GUI app in a Rex pane

Always start your local webserver/dev server first and verify it responds before opening Chrome.

```sh
# Open a URL in Chrome in a Rex split right beside the current pane
rex split -b "$REX_BLOCK" --split=right --label Chrome -- \
  terminal-app open chrome http://localhost:3000

# Open in frameless web-app mode (hides tabs, address bar, and banners — great on mobile/iPhone)
rex split -b "$REX_BLOCK" --split=right --label App -- \
  terminal-app open --app chrome http://localhost:3000

# Open in a new Rex tab instead of a split
rex window new Chrome -- terminal-app open chrome http://localhost:3000

# Open a native desktop app (Linux Xvfb or macOS)
rex split -b "$REX_BLOCK" --split=right --label Calculator -- \
  terminal-app open Calculator
```

> **Flag placement tip:** Put `rex` flags (like `--json`, `--focus=false`, `--label`) **before** `--`, and `terminal-app` flags/arguments **after** `--`.

### Useful `open` options

| Flag | Purpose |
| --- | --- |
| `--app` | Launch Chrome in frameless app mode (no tabs, URL bar, or banner) |
| `--mobile` | Force a mobile responsive viewport |
| `--dpr N` | Override device pixel ratio (default: auto — 3x iPhone, 2x MacBook, 1x std) |
| `--fps N` | Target frame rate cap (default: `120`) |
| `--transport auto\|direct\|shm` | Force Kitty transport (`auto` uses `t=s` locally / in Rex and `t=d,f=24,o=z` over SSH) |
| `--profile DIR` | Reuse a persistent Chrome/Firefox profile directory instead of an isolated temp profile |
| `--window TITLE` | macOS: attach to a specific window whose title contains `TITLE` |
| `--no-virtual-display` | macOS: capture the window in-place without creating a `CGVirtualDisplay` |
| `--keep-running` | Keep the app running after the pane closes |

Resolution and DPR automatically adapt when the user switches between iPhone (mobile layout), MacBook Pro (2x Retina desktop/split), or resizes/rotates panes.

## 3. Inspect and drive a running pane from the CLI

Every running `terminal-app` pane exposes a local Unix-socket IPC server for automation:

```sh
# List active panes (includes pid, app, pixel width/height, logical CSS size, dpr, Rex block ID)
terminal-app ls --json

# Capture a PNG screenshot of the live window (prints path and pixel dimensions)
terminal-app screenshot /tmp/pane.png

# Click / tap at pixel coordinates (matching the screenshot's width x height)
terminal-app tap 240 420
terminal-app tap 240 420 --button right

# Hover / move cursor
terminal-app move 300 200

# Type text at the focused input
terminal-app type "hello world"

# Send key chords or special keys (ctrl+l, cmd+r, return, esc, tab, backspace, up, down, f5...)
terminal-app key ctrl+l
terminal-app key return

# Scroll up, down, left, or right (optional step count, default 3)
terminal-app scroll down 5
terminal-app scroll up 3

# Close the pane and shut down its app cleanly
terminal-app close
```

When multiple panes are open, select a specific pane with `--pane NAME|BLOCK|PID`:

```sh
terminal-app --pane "$BLOCK_ID" screenshot /tmp/pane.png
terminal-app --pane Chrome tap 200 150
```

## 4. Recommended agent verification loop

1. Start the dev server (in background/daemon) and verify it is listening (`curl -sI http://127.0.0.1:PORT`).
2. Launch Chrome in a Rex split pane (`rex split -b "$REX_BLOCK" --split=right --label Chrome -- terminal-app open chrome http://127.0.0.1:PORT`).
3. Wait ~2s for Chrome to load, then run `terminal-app screenshot /tmp/preview.png` and read the image to verify layout, responsiveness, and rendering.
4. Use `tap`, `type`, `key`, and `scroll` to test interactive flows, taking screenshots after actions to verify state changes.
5. Leave the pane open if the user asked to view/use it, or run `terminal-app close` when tearing down temporary tests.

## 5. Controls & troubleshooting

- Inside a pane: **`Ctrl+Q`** closes cleanly; **`Ctrl+Esc`** pauses/resumes keyboard & mouse forwarding.
- Run `terminal-app doctor` to check `Xvfb`, browsers, macOS Accessibility / Screen Recording permissions, and Kitty graphics support.
- Run `terminal-app bench` to verify SIMD diff/swizzle and capture FPS.
- Debug logs (`TERMINAL_APP_DEBUG=1`):
  - Linux: `~/.local/state/terminal-app/terminal-app.log`
  - macOS: `~/Library/Logs/terminal-app.log`
