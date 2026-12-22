#!/usr/bin/env bash
# Build Claude Usage Indicator, install it for the current user, start it at login, and start it now.
set -euo pipefail

SRC="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="$HOME/.local/share/claude-usage-indicator"
BIN="$HOME/.local/bin/claude-usage-indicator"
DESKTOP_FILE="$HOME/.local/share/applications/claude-usage-indicator.desktop"
AUTOSTART_FILE="$HOME/.config/autostart/claude-usage-indicator.desktop"
CARGO="$(command -v cargo || echo "$HOME/.cargo/bin/cargo")"

if [ ! -x "$CARGO" ]; then
  echo "Rust is not installed. Install it from https://rustup.rs, then run this again." >&2
  exit 1
fi
if ! pkg-config --exists gtk+-3.0; then
  echo "Missing the GTK3 development files. Install them with:" >&2
  echo "  sudo apt install libgtk-3-dev" >&2
  exit 1
fi

"$CARGO" build --release --manifest-path "$SRC/Cargo.toml"

install -Dm755 "$SRC/target/release/claude-usage-indicator" "$APP_DIR/claude-usage-indicator"
install -Dm644 "$SRC/claude-usage.svg" "$APP_DIR/claude-usage.svg"
mkdir -p "$(dirname "$BIN")" "$(dirname "$DESKTOP_FILE")" "$(dirname "$AUTOSTART_FILE")"
ln -sf "$APP_DIR/claude-usage-indicator" "$BIN"

cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=Claude Usage Indicator
Comment=Show the plan usage of Claude, Codex and Antigravity accounts in the top bar
Exec=$APP_DIR/claude-usage-indicator
Icon=$APP_DIR/claude-usage.svg
Terminal=false
Categories=Utility;
X-GNOME-Autostart-enabled=true
EOF
cp "$DESKTOP_FILE" "$AUTOSTART_FILE"

# Replace a running copy (an older version, or one started from target/) with the installed one.
if pkill -f '(^|/)claude-usage-indicator$'; then
  sleep 1
fi
setsid -f "$APP_DIR/claude-usage-indicator" >/dev/null 2>&1 </dev/null

echo "Installed to $APP_DIR and started."
echo "It starts at every login; run 'claude-usage-indicator' or open it from Activities after quitting it."
