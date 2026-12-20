#!/usr/bin/env bash
# Installs an unpacked SuperDesktop Linux release for the current user.
#   ./install.sh [--autostart] [--no-extension]
#   ./install.sh --uninstall
# PREFIX defaults to ~/.local: binaries in $PREFIX/lib/superdesktop, the
# launcher at $PREFIX/bin/superdesktop.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
prefix="${PREFIX:-$HOME/.local}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
config="${XDG_CONFIG_HOME:-$HOME/.config}"
desktop_id="io.github.damody.SuperDesktop.desktop"
autostart=0 extension=1 uninstall=0
for arg in "$@"; do
    case "$arg" in
        --autostart) autostart=1 ;;
        --no-extension) extension=0 ;;
        --uninstall) uninstall=1 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done
if [ "$uninstall" = 1 ]; then
    rm -rf "$prefix/lib/superdesktop"
    rm -f "$prefix/bin/superdesktop" "$data/applications/$desktop_id" "$config/autostart/$desktop_id"
    "$here/install-gnome-extension.sh" --uninstall
    exit 0
fi
mkdir -p "$prefix/lib/superdesktop" "$prefix/bin" "$data/applications"
cp -f "$here"/lib/superdesktop/* "$prefix/lib/superdesktop/"
ln -sfn "$prefix/lib/superdesktop/superdesktop-app" "$prefix/bin/superdesktop"
sed "s|@BIN@|$prefix/lib/superdesktop/superdesktop-app|" \
    "$here/share/applications/$desktop_id" > "$data/applications/$desktop_id"
if [ "$autostart" = 1 ]; then
    mkdir -p "$config/autostart"
    cp "$data/applications/$desktop_id" "$config/autostart/$desktop_id"
fi
if [ "$extension" = 1 ]; then
    "$here/install-gnome-extension.sh"
fi
echo "installed: $prefix/bin/superdesktop"
