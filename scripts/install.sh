#!/usr/bin/env sh
set -eu

INSTALL_DIR="${TERMINAL_APP_INSTALL_DIR:-$HOME/.local/bin}"
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_DIR="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"

echo "Building terminal-app (release)..."
cargo build --release --manifest-path "$REPO_DIR/Cargo.toml"

mkdir -p "$INSTALL_DIR"
cp "$REPO_DIR/target/release/terminal-app" "$INSTALL_DIR/terminal-app.tmp.$$"
chmod +x "$INSTALL_DIR/terminal-app.tmp.$$"
mv -f "$INSTALL_DIR/terminal-app.tmp.$$" "$INSTALL_DIR/terminal-app"

echo "Installed to $INSTALL_DIR/terminal-app"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "Note: add $INSTALL_DIR to your PATH." ;;
esac
