#!/usr/bin/env bash
# GUI smoke test, run inside headless-session.sh:
#   scripts/linux/headless-session.sh wayland scripts/linux/smoke.sh <out-dir> [app-binary]
# Starts SuperDesktop for a bounded time, then records its X11 windows, their
# EWMH properties and the root work area, and captures each mapped window.
# SD_SMOKE_SHELL= (empty) runs the preview mode instead of --shell.
set -uo pipefail
out="${1:?out dir}"; app="${2:-${CARGO_TARGET_DIR:-$(dirname "$0")/../../../SuperDesktop-host/target}/release/superdesktop-app}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
"$app" --verification-capture-ms "${SD_SMOKE_MS:-20000}" ${SD_SMOKE_SHELL---shell} >"$out/app.log" 2>&1 &
app_pid=$!
# Every window of the app at any depth (the window manager reparents clients).
app_windows() {
    for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
        [ "$(xprop -id "$id" _NET_WM_PID 2>/dev/null | awk '{print $3}')" = "$app_pid" ] && echo "$id"
    done
}
sleep "${SD_SMOKE_SETTLE:-10}"
{
    echo "DISPLAY=$DISPLAY WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-}"
    xprop -root _NET_WORKAREA _NET_CLIENT_LIST _NET_ACTIVE_WINDOW _NET_NUMBER_OF_DESKTOPS
    xwininfo -root -children | grep -E '^\s+0x' || true
} > "$out/windows.txt" 2>&1
for id in $(app_windows); do
    state="$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')"
    {
        echo "== $id ($state)"
        xwininfo -id "$id" | grep -E 'Absolute|Width|Height'
        xprop -id "$id" WM_NAME _NET_WM_WINDOW_TYPE _NET_WM_STATE _NET_WM_STRUT_PARTIAL _NET_WM_DESKTOP
    } >> "$out/app-windows.txt" 2>&1
    [ "$state" = IsViewable ] && xwd -silent -id "$id" -out "$out/window-$id.xwd" 2>/dev/null
done
[ -n "${SD_SCREENSHOT_DISPLAY:-}" ] && xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/root.xwd"
if [ -n "${SD_SMOKE_ACTIONS:-}" ]; then
    # Optional follow-up commands (e.g. --shell-action toggle-start) with captures.
    for action in $SD_SMOKE_ACTIONS; do
        "$app" --shell-action "$action" >>"$out/app.log" 2>&1
        sleep 2
        for id in $(app_windows); do
            [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
            xwd -silent -id "$id" -out "$out/$action-$id.xwd" 2>/dev/null
            echo "$action $id $(xwininfo -id "$id" | grep -E 'Absolute|Width|Height' | tr -s ' \n' ' ')" >> "$out/actions.txt"
        done
        [ -n "${SD_SCREENSHOT_DISPLAY:-}" ] && xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/$action-root.xwd"
    done
fi
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
