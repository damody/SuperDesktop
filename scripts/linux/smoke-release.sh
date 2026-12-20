#!/usr/bin/env bash
# Release scenario, run inside headless-session.sh (wayland or x11 mode):
#   scripts/linux/headless-session.sh <mode> scripts/linux/smoke-release.sh <out-dir> <tarball>
# Installs the release tarball into the session's isolated HOME with
# install.sh --autostart, starts the installed launcher the way a login does
# (no verification flags), then: opens Start, searches "smoke clock" and
# launches it, opens a second window, switches with a taskbar click and with
# Alt+Tab. steps.txt records the active window after each step; the app is
# stopped with SIGTERM at the end (its own PID only).
set -uo pipefail
out="${1:?out dir}"; tarball="${2:?release tarball}"
mkdir -p "$out" "$XDG_DATA_HOME/applications"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
unpack="$out/unpacked"
rm -rf "$unpack" "$HOME/.local/lib/superdesktop"; mkdir -p "$unpack"
tar -C "$unpack" -xzf "$tarball"
"$unpack"/*/install.sh --autostart > "$out/install.txt" 2>&1
{
    echo "install exit=$?"
    ls -l "$HOME/.local/bin/superdesktop" "$HOME/.local/lib/superdesktop"
    echo "--- applications"; cat "$XDG_DATA_HOME/applications/io.github.damody.SuperDesktop.desktop"
    echo "--- autostart"; ls "$XDG_CONFIG_HOME/autostart"
    echo "--- extension"; ls "$XDG_DATA_HOME/gnome-shell/extensions/superdesktop-windows@damody.github.io"
    echo "enabled-extensions: $(gsettings get org.gnome.shell enabled-extensions 2>&1)"
} >> "$out/install.txt" 2>&1
cat > "$XDG_DATA_HOME/applications/superdesktop-smoke-clock.desktop" <<'ENTRY'
[Desktop Entry]
Type=Application
Name=Smoke Clock
Exec=xclock -update 1
Icon=org.gnome.clocks
Categories=Utility;
ENTRY
# The autostart entry's Exec line is the command a login runs.
app="$(sed -n 's/^Exec=//p' "$XDG_CONFIG_HOME/autostart/io.github.damody.SuperDesktop.desktop")"
"$app" >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-10}"
height="$(xwininfo -root | awk '/Height/ {print $2}')"
task_y=$(( height - 60 ))
capture() {
    if [ -n "${SD_SCREENSHOT_DISPLAY:-}" ]; then
        xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/$1.xwd"
        return
    fi
    for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
        [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
        [ "$(xwininfo -id "$id" | awk '/Width/ {print $2}')" -gt 20 ] || continue
        xwd -silent -id "$id" -out "$out/$1-$id.xwd"
    done
}
record() {
    local active
    active="$(xprop -root _NET_ACTIVE_WINDOW | grep -oE '0x[0-9a-f]+$')"
    echo "== $1: active $active $(xprop -id "$active" WM_CLASS 2>/dev/null | cut -d= -f2)" >> "$out/steps.txt"
    capture "$1"
}
: > "$out/steps.txt"
echo "processes: $(ps -o comm= --ppid "$app_pid" | sort | tr '\n' ' ')" >> "$out/steps.txt"
record 01-started
"$app" --shell-action toggle-start >>"$out/app.log" 2>&1; sleep 2
xdotool type --delay 120 "smoke clock"; sleep 3
record 02-start-search
xdotool key Return; sleep 5
record 03-launched
xeyes -title "Second window" & second=$!
sleep 3
record 04-second-window
xdotool mousemove 168 "$task_y" click 1; sleep 2
record 05-taskbar-click-first
"$app" --shell-action alt-tab-forward >>"$out/app.log" 2>&1; sleep 1.5
record 06-alt-tab-open
"$app" --shell-action alt-tab-commit >>"$out/app.log" 2>&1; sleep 1.5
record 07-alt-tab-commit
for id in $(xprop -root _NET_CLIENT_LIST | grep -oE '0x[0-9a-f]+'); do
    echo "client $id $(xprop -id "$id" WM_CLASS 2>/dev/null | cut -d= -f2)"
done >> "$out/steps.txt"
kill "$second" 2>/dev/null
kill -TERM "$app_pid"; wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
