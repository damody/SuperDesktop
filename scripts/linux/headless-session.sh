#!/usr/bin/env bash
# Runs a command inside an isolated headless GNOME session for GUI smoke tests.
#
#   scripts/linux/headless-session.sh wayland|wayland-native|x11 <command...>
#
# Everything lives under $SD_SESSION_HOME (HOME, XDG_* and the session bus),
# so the user's desktop, settings and running programs are never touched.
#   wayland: headless GNOME Shell (Wayland) with its on-demand XWayland, the
#            way the app runs in a GNOME Wayland session. Mutter only finishes
#            XWayland setup after systemd starts the session's X11 units; the
#            isolated bus has no systemd, so SD_FAKE_SYSTEMD must name a
#            stand-in that completes every StartUnit job (see LINUX_HANDOFF).
#   wayland-native: the same shell without XWayland and the app's native
#            Wayland backend (SUPERDESKTOP_BACKEND=wayland).
#   x11:     a rootful Xwayland display hosted by a headless compositor, with
#            GNOME Shell as its X11 window manager (a GNOME on Xorg stand-in).
# The command sees DISPLAY / WAYLAND_DISPLAY plus SD_SCREENSHOT_DISPLAY, the X
# display whose root window `xwd -root` can capture (x11 mode only).
# SD_GNOME_EXTENSION=<dir> installs and enables that GNOME Shell extension.
set -euo pipefail
mode="${1:?wayland|wayland-native|x11}"; shift
home="${SD_SESSION_HOME:-/home/damody/work/sd-verify-home}"
size="${SD_SESSION_SIZE:-1600x900}"
mkdir -p "$home"/{config,data,cache,runtime}
chmod 700 "$home/runtime"
export HOME="$home" XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
    XDG_CACHE_HOME="$home/cache" XDG_RUNTIME_DIR="$home/runtime" \
    XDG_CURRENT_DESKTOP=GNOME XDG_SESSION_DESKTOP=gnome
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SESSION_MANAGER
inner="$(mktemp "$home/runtime/session-XXXXXX.sh")"
cat > "$inner" <<'INNER'
#!/usr/bin/env bash
set -uo pipefail
mode="$1"; size="$2"; shift 2
log="$XDG_RUNTIME_DIR/gnome-shell-$mode.log"
pids=()
# The session runs in its own process group (setsid below); ending it stops
# every process it started, including children of dbus-run-session.
cleanup() {
    trap '' TERM
    for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null; done
    sleep 1
    kill -TERM -- "-$(ps -o pgid= -p $$ | tr -d ' ')" 2>/dev/null
}
trap cleanup EXIT
wait_for() { for _ in $(seq 1 100); do eval "$1" && return 0; sleep 0.2; done; echo "timeout: $1" >&2; return 1; }
# In x11 mode the Wayland compositor only hosts Xwayland, so it gets a bus of
# its own; the X11 GNOME Shell and the command share this session's bus.
# SD_GNOME_EXTENSION names an extension directory to install and enable.
if [ -n "${SD_GNOME_EXTENSION:-}" ]; then
    uuid="$(basename "$SD_GNOME_EXTENSION")"
    mkdir -p "$XDG_DATA_HOME/gnome-shell/extensions"
    rm -rf "$XDG_DATA_HOME/gnome-shell/extensions/$uuid"
    cp -r "$SD_GNOME_EXTENSION" "$XDG_DATA_HOME/gnome-shell/extensions/$uuid"
    gsettings set org.gnome.shell disable-user-extensions false
    gsettings set org.gnome.shell enabled-extensions "['$uuid']"
fi
# A socket left by an interrupted session would pass the readiness check.
rm -f "$XDG_RUNTIME_DIR"/wayland-0 "$XDG_RUNTIME_DIR"/wayland-0.lock
before="$(ls /tmp/.X11-unix 2>/dev/null | sort)"
new_display() { comm -13 <(echo "$before") <(ls /tmp/.X11-unix 2>/dev/null | sort) | head -1 | sed 's/^X/:/'; }
if [ "$mode" = wayland ]; then
    "${SD_FAKE_SYSTEMD:?SD_FAKE_SYSTEMD must name the systemd stand-in}" >"$XDG_RUNTIME_DIR/fake-systemd.log" 2>&1 &
    pids+=($!)
    wait_for 'gdbus call --session -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus.NameHasOwner org.freedesktop.systemd1 2>/dev/null | grep -q true' || exit 1
    gnome-shell --headless --wayland --virtual-monitor "$size" >"$log" 2>&1 &
elif [ "$mode" = wayland-native ]; then
    gnome-shell --headless --wayland --no-x11 --virtual-monitor "$size" >"$log" 2>&1 &
else
    dbus-run-session -- gnome-shell --headless --wayland --no-x11 --virtual-monitor "$size" >"$log" 2>&1 &
fi
pids+=($!)
wait_for '[ -S "$XDG_RUNTIME_DIR/wayland-0" ]' || exit 1
export WAYLAND_DISPLAY=wayland-0
if [ "$mode" = wayland ]; then
    wait_for '[ -n "$(new_display)" ]' || exit 1
    export DISPLAY="$(new_display)"
    wait_for 'ls "$XDG_RUNTIME_DIR"/.mutter-Xwaylandauth.* >/dev/null 2>&1' || exit 1
    XAUTHORITY="$(ls "$XDG_RUNTIME_DIR"/.mutter-Xwaylandauth.* | head -1)"
    export XAUTHORITY
elif [ "$mode" = wayland-native ]; then
    export SUPERDESKTOP_BACKEND=wayland
else
    free=91; while [ -e "/tmp/.X11-unix/X$free" ]; do free=$((free + 1)); done
    Xwayland ":$free" -geometry "$size" -noreset >"$XDG_RUNTIME_DIR/xwayland-$free.log" 2>&1 &
    pids+=($!)
    wait_for "[ -S /tmp/.X11-unix/X$free ]" || exit 1
    export DISPLAY=":$free"
    DISPLAY=":$free" gnome-shell --x11 --replace >"$XDG_RUNTIME_DIR/gnome-shell-x11-wm.log" 2>&1 &
    pids+=($!)
    wait_for "xprop -display :$free -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -q window" || exit 1
    unset WAYLAND_DISPLAY
    export SD_SCREENSHOT_DISPLAY=":$free"
fi
# GNOME starts in the overview, which holds the keyboard; a desktop session
# normally starts on the workspace. Toolkits must not reach the compositor's
# default wayland-0 socket behind the X11 display's back.
if [ "$mode" = x11 ]; then
    export GDK_BACKEND=x11 QT_QPA_PLATFORM=xcb
fi
sleep 2
gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
    --method org.freedesktop.DBus.Properties.Set org.gnome.Shell OverviewActive "<false>" >/dev/null 2>&1 \
    || echo "could not leave the GNOME overview" >&2
sleep 1
timeout --kill-after=10 "${SD_SESSION_TIMEOUT:-300}" "$@"
INNER
chmod +x "$inner"
trap 'rm -f "$inner"' EXIT
setsid --wait dbus-run-session -- "$inner" "$mode" "$size" "$@"
