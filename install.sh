#!/usr/bin/env bash
# Builds and installs Anything for the current user (no root needed):
#   ~/.local/bin/anything, a launcher entry, the icon, and autostart at login (tray only).
# The global shortcut (default Ctrl+Alt+Space) is requested from the desktop through the
# GlobalShortcuts portal; GNOME asks you to confirm it the first time.
# Run with --uninstall to remove everything again.
# To install system-wide from the APT repository instead, see README.md.
set -euo pipefail
cd "$(dirname "$0")"

APP_ID=io.github.kmmuntasir.Anything
BIN="$HOME/.local/bin/anything"
APPS="$HOME/.local/share/applications"
DESKTOP="$APPS/$APP_ID.desktop"
AUTOSTART="$HOME/.config/autostart/$APP_ID.desktop"
ICON="$HOME/.local/share/icons/hicolor/scalable/apps/$APP_ID.svg"

pkill -x anything 2>/dev/null || true
# Files of the pre-release app id.
rm -f "$APPS/local.Anything.desktop" "$HOME/.config/autostart/local.Anything.desktop"

if [[ "${1:-}" == "--uninstall" ]]; then
  rm -f "$BIN" "$DESKTOP" "$AUTOSTART" "$ICON"
  rm -rf "${XDG_CACHE_HOME:-$HOME/.cache}/anything" "${XDG_CONFIG_HOME:-$HOME/.config}/anything"
  # A stale cache still lists the removed icon, which hides the one from the .deb package.
  gtk-update-icon-cache -qtf "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
  echo "Uninstalled."
  exit 0
fi

cargo build --release
install -Dm755 target/release/anything "$BIN"
install -Dm644 assets/logo.svg "$ICON"
scripts/desktop-entry.sh "$BIN" "" | install -Dm644 /dev/stdin "$DESKTOP"
scripts/desktop-entry.sh "$BIN" "--background" | install -Dm644 /dev/stdin "$AUTOSTART"
update-desktop-database "$APPS" 2>/dev/null || true
gtk-update-icon-cache -qtf "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

nohup "$BIN" --background >/dev/null 2>&1 &
echo "Installed $APP_ID and running in the tray. Press Ctrl+Alt+Space (confirm the shortcut when asked)."
