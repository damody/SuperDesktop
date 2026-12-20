#!/usr/bin/env bash
# Start menu search scenario, run inside headless-session.sh:
#   scripts/linux/headless-session.sh x11 scripts/linux/smoke-start-search.sh <out-dir> [query]
# Opens Start, types the query, captures the results, presses Enter and
# records the launched application's process and windows. A fixture desktop
# entry ("Smoke Clock", running xclock) is installed in the session's
# XDG_DATA_HOME, so the default query launches a plain X11 client.
set -uo pipefail
out="${1:?out dir}"; query="${2:-smoke clock}"
mkdir -p "$XDG_DATA_HOME/applications"
cat > "$XDG_DATA_HOME/applications/superdesktop-smoke-clock.desktop" <<'ENTRY'
[Desktop Entry]
Type=Application
Name=Smoke Clock
Comment=SuperDesktop start menu launch fixture
Exec=xclock -update 1
Icon=org.gnome.clocks
Categories=Utility;
ENTRY
app="${SD_APP:-$(dirname "$0")/../../../SuperDesktop-host/target/release/superdesktop-app}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
# The root window when it can be captured (x11 mode), else each SuperDesktop window.
capture() {
    if [ -n "${SD_SCREENSHOT_DISPLAY:-}" ]; then
        xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/$1.xwd"
        return
    fi
    for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
        [ "$(xprop -id "$id" _NET_WM_PID 2>/dev/null | awk '{print $3}')" = "$app_pid" ] || continue
        [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
        xwd -silent -id "$id" -out "$out/$1-$id.xwd"
    done
}
# Processes started inside this isolated session (their HOME is ours).
session_processes() {
    for pid in $(ls /proc | grep -E '^[0-9]+$'); do
        grep -qz "^HOME=$HOME\$" "/proc/$pid/environ" 2>/dev/null && echo "$pid $(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null)"
    done
}
"$app" --verification-capture-ms "${SD_SMOKE_MS:-40000}" --shell >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-8}"
session_processes | sort > "$out/processes-before.txt"
"$app" --shell-action toggle-start >>"$out/app.log" 2>&1
sleep 2
xdotool type --delay 120 "$query"
sleep 3
capture search-results
xdotool key Return
sleep 5
capture launched
session_processes | sort > "$out/processes-after.txt"
comm -13 "$out/processes-before.txt" "$out/processes-after.txt" > "$out/processes-new.txt"
# Launched applications must get the session's Wayland display back.
while read -r pid _; do
    echo "$pid WAYLAND_DISPLAY=$(tr '\0' '\n' < "/proc/$pid/environ" 2>/dev/null | sed -n 's/^WAYLAND_DISPLAY=//p')"
done < "$out/processes-new.txt" > "$out/processes-new-env.txt"
for id in $(xprop -root _NET_CLIENT_LIST | grep -oE '0x[0-9a-f]+'); do
    echo "$id $(xprop -id "$id" WM_CLASS _NET_WM_NAME 2>/dev/null | tr '\n' ' ')"
done > "$out/clients.txt"
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
