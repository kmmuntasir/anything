#!/usr/bin/env bash
# Prints the desktop entry. Usage: desktop-entry.sh <binary path> [extra arguments]
# The file must be installed as io.github.kmmuntasir.Anything.desktop: the desktop portal
# identifies the app (and its global shortcut) by that name.
set -euo pipefail
cat <<EOF
[Desktop Entry]
Type=Application
Name=Anything
GenericName=File Search
Comment=Find files and folders by name instantly
Exec=$1${2:+ $2}
Icon=io.github.kmmuntasir.Anything
Terminal=false
Categories=Utility;FileTools;
Keywords=search;find;locate;everything;files;
StartupNotify=true
StartupWMClass=io.github.kmmuntasir.Anything
EOF
