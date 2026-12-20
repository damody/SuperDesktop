#!/usr/bin/env bash
# Window list scenario, run inside headless-session.sh:
#   scripts/linux/headless-session.sh x11 scripts/linux/smoke-windows.sh <out-dir>
# Opens two fixture windows (xclock "Fixture A", xeyes "Fixture B") and drives
# the taskbar with xdotool: activate, minimize, restore, Alt+Tab, context menu.
# After every step the active window and each fixture's _NET_WM_STATE are
# appended to steps.txt. SD_TASK_A_X / SD_TASK_Y and SD_TASK_B_X / SD_TASK_B_Y
# are the button centres (defaults match the bottom two-row taskbar); with
# SD_CONTEXT_CLOSE_X / _Y the context menu's close item is clicked as well.
set -uo pipefail
out="${1:?out dir}"
app="${SD_APP:-$(dirname "$0")/../../../SuperDesktop-host/target/release/superdesktop-app}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
task_y="${SD_TASK_Y:-$(( $(xwininfo -root | awk '/Height/ {print $2}') - 60 ))}"
task_a="${SD_TASK_A_X:-168}"; task_b="${SD_TASK_B_X:-168}"
# With the default two-row taskbar the second button wraps to the lower row.
task_b_y="${SD_TASK_B_Y:-$(( task_y + 40 ))}"
"$app" --verification-capture-ms "${SD_SMOKE_MS:-60000}" --shell >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-8}"
xclock -title "Fixture A" -update 1 & fixture_a=$!
sleep 2
xeyes -title "Fixture B" & fixture_b=$!
sleep 3
window_of() { xdotool search --pid "$1" --name "$2" 2>/dev/null | head -1; }
win_a="$(window_of "$fixture_a" "Fixture A")"; win_b="$(window_of "$fixture_b" "Fixture B")"
capture() {
    if [ -n "${SD_SCREENSHOT_DISPLAY:-}" ]; then
        xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/$1.xwd"
    else
        for id in $(xprop -root _NET_CLIENT_LIST | grep -oE '0x[0-9a-f]+'); do
            [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] && xwd -silent -id "$id" -out "$out/$1-$id.xwd"
        done
    fi
}
record() {
    local step="$1" active
    active="$(xprop -root _NET_ACTIVE_WINDOW | grep -oE '0x[0-9a-f]+$')"
    {
        echo "== $step"
        echo "active: $active ($(xprop -id "$active" WM_NAME 2>/dev/null | cut -d= -f2))"
        for name in A B; do
            local id="$win_a"
            [ "$name" = B ] && id="$win_b"
            echo "$name $id: $(xprop -id "$id" _NET_WM_STATE 2>/dev/null | cut -d= -f2) map=$(xwininfo -id "$id" 2>/dev/null | awk -F': ' '/Map State/ {print $2}')"
        done
    } >> "$out/steps.txt"
    capture "$step"
}
click() { xdotool mousemove "$1" "$2" click "${3:-1}"; sleep 1.5; }
record 01-two-windows
click "$task_a" "$task_y"; record 02-click-a
click "$task_a" "$task_y"; record 03-click-a-again
click "$task_a" "$task_y"; record 04-click-a-third
"$app" --shell-action alt-tab-forward >>"$out/app.log" 2>&1; sleep 1.5; record 05-alt-tab-open
"$app" --shell-action alt-tab-commit >>"$out/app.log" 2>&1; sleep 1.5; record 06-alt-tab-commit
click "$task_b" "$task_b_y" 3; record 07-context-menu-b
if [ -n "${SD_CONTEXT_CLOSE_X:-}" ]; then
    click "$SD_CONTEXT_CLOSE_X" "${SD_CONTEXT_CLOSE_Y:?}"; sleep 1; record 08-closed-b
    xprop -root _NET_CLIENT_LIST >> "$out/steps.txt"
else
    xdotool key Escape
fi
kill "$fixture_a" "$fixture_b" 2>/dev/null
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
