#!/usr/bin/env bash
# Builds dist/anything_<version>_amd64.deb from a release build.
# Needs only dpkg-deb. Run from anywhere; set SKIP_BUILD=1 to reuse target/release/anything.
set -euo pipefail
cd "$(dirname "$0")/.."

APP_ID=io.github.kmmuntasir.Anything
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=amd64
[[ "${SKIP_BUILD:-}" == 1 ]] || cargo build --release

ROOT=$(mktemp -d)
chmod 755 "$ROOT"
trap 'rm -rf "$ROOT"' EXIT

install -Dm755 target/release/anything "$ROOT/usr/bin/anything"
# The root helper for live updates; the polkit policy ties its action to this exact binary.
install -Dm755 target/release/anything-watch "$ROOT/usr/lib/anything/anything-watch"
install -Dm644 data/io.github.kmmuntasir.Anything.watch.policy \
  "$ROOT/usr/share/polkit-1/actions/io.github.kmmuntasir.Anything.watch.policy"
install -Dm644 assets/logo.svg "$ROOT/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
scripts/desktop-entry.sh /usr/bin/anything "" \
  | install -Dm644 /dev/stdin "$ROOT/usr/share/applications/$APP_ID.desktop"
# Start in the tray at login, for every user (each can turn it off in Tools → Start with System).
scripts/desktop-entry.sh /usr/bin/anything "--background" \
  | install -Dm644 /dev/stdin "$ROOT/etc/xdg/autostart/$APP_ID.desktop"
install -Dm644 README.md "$ROOT/usr/share/doc/anything/README.md"
install -Dm644 LICENSE "$ROOT/usr/share/doc/anything/copyright"

SIZE=$(du -sk "$ROOT/usr" | cut -f1)
mkdir -p "$ROOT/DEBIAN"
cat > "$ROOT/DEBIAN/control" <<EOF
Package: anything
Version: $VERSION
Architecture: $ARCH
Maintainer: Muntasir Billah Munna <kmmuntasir@gmail.com>
Installed-Size: $SIZE
Depends: libc6, libgcc-s1, libxcb1, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0, libvulkan1, libwayland-client0, libglib2.0-bin, xdg-utils, polkitd | policykit-1
Recommends: mesa-vulkan-drivers | vulkan-icd, xdg-desktop-portal, gnome-shell-extension-appindicator
Section: utils
Priority: optional
Homepage: https://github.com/kmmuntasir/anything
Description: Find files and folders by name instantly
 Anything indexes the names of all files and folders on local ext4, NTFS,
 FAT, exFAT, Btrfs, XFS and F2FS drives and on mounted network shares, and
 finds them as you type. It lives in the system tray and opens with a global
 keyboard shortcut. With live updates (optional, one administrator password
 per login) the index follows file changes as they happen.
EOF
cat > "$ROOT/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf /usr/share/icons/hicolor || true
EOF
cp "$ROOT/DEBIAN/postinst" "$ROOT/DEBIAN/postrm"
chmod 755 "$ROOT/DEBIAN/postinst" "$ROOT/DEBIAN/postrm"

mkdir -p dist
OUT="dist/anything_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$ROOT" "$OUT"
echo "$OUT"
