#!/usr/bin/env bash
# Install Claude Usage Indicator for the current user, start it at login, and start it now.
set -euo pipefail

SRC="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="$HOME/.local/share/claude-usage-indicator"
BIN="$HOME/.local/bin/claude-usage-indicator"
DESKTOP_FILE="$HOME/.local/share/applications/claude-usage-indicator.desktop"
AUTOSTART_FILE="$HOME/.config/autostart/claude-usage-indicator.desktop"

# The script imports GTK and AppIndicator on start, so --help fails if a package is missing.
if ! /usr/bin/python3 "$SRC/claude_usage_indicator.py" --help >/dev/null 2>&1; then
  echo "Missing GTK/AppIndicator bindings for /usr/bin/python3. Install them with:" >&2
  echo "  sudo apt install python3-gi gir1.2-gtk-3.0 gir1.2-ayatanaappindicator3-0.1" >&2
  exit 1
fi

install -Dm755 "$SRC/claude_usage_indicator.py" "$APP_DIR/claude_usage_indicator.py"
install -Dm644 "$SRC/claude-usage.svg" "$APP_DIR/claude-usage.svg"
mkdir -p "$(dirname "$BIN")" "$(dirname "$DESKTOP_FILE")" "$(dirname "$AUTOSTART_FILE")"
ln -sf "$APP_DIR/claude_usage_indicator.py" "$BIN"

cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=Claude Usage Indicator
Comment=Show the plan usage of several Claude accounts in the top bar
Exec=$APP_DIR/claude_usage_indicator.py
Icon=$APP_DIR/claude-usage.svg
Terminal=false
Categories=Utility;
X-GNOME-Autostart-enabled=true
EOF
cp "$DESKTOP_FILE" "$AUTOSTART_FILE"

# Replace a running copy (an older version, or one started from this folder) with the installed one.
if pkill -f '^(/usr/bin/)?python3 [^ ]*claude_usage_indicator\.py$'; then
  sleep 1
fi
setsid -f "$APP_DIR/claude_usage_indicator.py" >/dev/null 2>&1 </dev/null

echo "Installed to $APP_DIR and started."
echo "It starts at every login; run 'claude-usage-indicator' or open it from Activities after quitting it."
