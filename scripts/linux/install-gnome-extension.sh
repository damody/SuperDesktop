#!/usr/bin/env bash
# Installs and enables the SuperDesktop GNOME Shell extension for the current
# user. Works from the repository and from an unpacked release tarball.
#   install-gnome-extension.sh [--no-enable | --uninstall]
# GNOME Shell loads new extensions only after logging in again on Wayland
# (on X11, Alt+F2 "r" also works).
set -euo pipefail
uuid="superdesktop-windows@damody.github.io"
here="$(cd "$(dirname "$0")" && pwd)"
source=""
for candidate in "$here/share/gnome-shell/extensions/$uuid" "$here/../../crates/platform-linux/gnome-extension/$uuid"; do
    [ -f "$candidate/metadata.json" ] && { source="$candidate"; break; }
done
target="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/$uuid"
case "${1:-}" in
    --uninstall)
        command -v gnome-extensions >/dev/null && gnome-extensions disable "$uuid" 2>/dev/null || true
        rm -rf "$target"
        echo "removed $target"
        exit 0
        ;;
esac
[ -n "$source" ] || { echo "extension files not found next to $0" >&2; exit 1; }
mkdir -p "$target"
cp "$source/metadata.json" "$source/extension.js" "$target/"
echo "installed $target"
if [ "${1:-}" != --no-enable ]; then
    if command -v gnome-extensions >/dev/null && gnome-extensions enable "$uuid" 2>/dev/null; then
        echo "enabled $uuid"
    else
        # The shell does not know the extension until it rescans (next login);
        # record it in the enabled list so it starts then.
        current="$(gsettings get org.gnome.shell enabled-extensions 2>/dev/null || echo '@as []')"
        case "$current" in
            *"'$uuid'"*) ;;
            "@as []"|"[]") gsettings set org.gnome.shell enabled-extensions "['$uuid']" ;;
            *) gsettings set org.gnome.shell enabled-extensions "${current%]}, '$uuid']" ;;
        esac
        echo "added $uuid to org.gnome.shell enabled-extensions (active after next login)"
    fi
fi
