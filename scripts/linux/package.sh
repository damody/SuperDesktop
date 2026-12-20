#!/usr/bin/env bash
# Builds the Linux release and packs it as a tarball:
#   scripts/linux/package.sh [out-dir]
# Heavy: wrap it the same way as other release builds (flock + systemd-run).
# SD_SKIP_BUILD=1 packs the binaries already in the release target directory.
# SUPEREXPLORER_DIR=<dir with SuperExplorer> also bundles SuperExplorer and its
# helpers, so "Open in SuperExplorer" works without SUPEREXPLORER_PATH.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
host="$(cd "$repo/.." && pwd)/SuperDesktop-host"
out="${1:-$host/dist}"
release="${SD_RELEASE_DIR:-$host/target/release}"
binaries=(superdesktop-app shell-provider-host notification-area-host system-status-host taskbar-state-host)
superexplorer_binaries=(SuperExplorer superexplorer-shell-reveal explorer-extension-broker explorer-extension-worker superexplorer-indexed-search)
extension_uuid="superdesktop-windows@damody.github.io"

if [ "${SD_SKIP_BUILD:-0}" != 1 ]; then
    packages=()
    for binary in "${binaries[@]}"; do packages+=(-p "$binary"); done
    "$here/cargo.sh" build --release "${packages[@]}"
fi

version="$(awk -F'"' '/^\[workspace.package\]/ {section=1} section && /^version/ {print $2; exit}' "$repo/Cargo.toml")"
name="superdesktop-$version-linux-$(uname -m)"
stage="$out/$name"
rm -rf "$stage"
mkdir -p "$stage/lib/superdesktop" "$stage/share/applications" "$stage/share/gnome-shell/extensions"
for binary in "${binaries[@]}"; do
    install -m 755 "$release/$binary" "$stage/lib/superdesktop/$binary"
done
if [ -n "${SUPEREXPLORER_DIR:-}" ]; then
    for binary in "${superexplorer_binaries[@]}"; do
        [ -x "$SUPEREXPLORER_DIR/$binary" ] && install -m 755 "$SUPEREXPLORER_DIR/$binary" "$stage/lib/superdesktop/$binary"
    done
    [ -x "$stage/lib/superdesktop/SuperExplorer" ] || { echo "SuperExplorer not found in $SUPEREXPLORER_DIR" >&2; exit 1; }
fi
cp -r "$repo/crates/platform-linux/gnome-extension/$extension_uuid" "$stage/share/gnome-shell/extensions/"
cat > "$stage/share/applications/io.github.damody.SuperDesktop.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=SuperDesktop
Comment=Taskbar, Start menu and desktop
Exec=@BIN@
Icon=user-desktop
Categories=System;
StartupNotify=false
X-GNOME-Autostart-Delay=2
EOF
install -m 755 "$here/install.sh" "$stage/install.sh"
install -m 755 "$here/install-gnome-extension.sh" "$stage/install-gnome-extension.sh"
cat > "$stage/README.txt" <<EOF
SuperDesktop $version for Linux (GNOME on Wayland or X11, other EWMH desktops on X11)

Install for the current user (into ~/.local):
    ./install.sh                 # binaries, menu entry, GNOME Shell extension
    ./install.sh --autostart     # also start SuperDesktop at login
    ./install.sh --uninstall

Run:
    ~/.local/bin/superdesktop

SuperExplorer: bundled when present in lib/superdesktop; otherwise set
SUPEREXPLORER_PATH to its executable.

On GNOME Wayland the window list of native Wayland apps comes from the GNOME
Shell extension "$extension_uuid"; enable it with
./install-gnome-extension.sh (takes effect after logging in again).
EOF
tar -C "$out" -czf "$out/$name.tar.gz" "$name"
echo "$out/$name.tar.gz"
