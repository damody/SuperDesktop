#!/usr/bin/env bash
# Wayland window list scenario (GNOME Wayland with the SuperDesktop GNOME Shell
# extension), run inside headless-session.sh:
#   SD_GNOME_EXTENSION=crates/platform-linux/gnome-extension/superdesktop-windows@damody.github.io \
#   scripts/linux/headless-session.sh wayland scripts/linux/smoke-wayland-windows.sh <out-dir>
# Opens two native Wayland windows (tools/fixture-window.js) and drives their
# taskbar buttons:
# activate, minimize, restore, Alt+Tab, close from the jump list. The
# extension's window list is appended to steps.txt after every step.
set -uo pipefail
out="${1:?out dir}"
app="${SD_APP:-$(dirname "$0")/../../../SuperDesktop-host/target/release/superdesktop-app}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
task_y="${SD_TASK_Y:-$(( $(xwininfo -root | awk '/Height/ {print $2}') - 60 ))}"
task_x="${SD_TASK_X:-168}"; task_b_y="${SD_TASK_B_Y:-$(( task_y + 40 ))}"
close_x="${SD_CONTEXT_CLOSE_X:-100}"; close_y="${SD_CONTEXT_CLOSE_Y:-778}"
"$app" --verification-capture-ms "${SD_SMOKE_MS:-60000}" --shell >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-8}"
fixture="$(dirname "$0")/tools/fixture-window.js"
gjs -m "$fixture" "Wayland Fixture A" >/dev/null 2>&1 & fixture_a=$!
sleep 2
gjs -m "$fixture" "Wayland Fixture B" >/dev/null 2>&1 & fixture_b=$!
sleep 3
record() {
    {
        echo "== $1"
        # title minimized=… focused=… per fixture window, from the extension.
        gdbus call --session --dest io.github.damody.SuperDesktop.Windows \
            --object-path /io/github/damody/SuperDesktop/Windows \
            --method io.github.damody.SuperDesktop.Windows1.List \
            | grep -oE "'Wayland Fixture [AB]', '[^']*', '[^']*', (uint32 )?[0-9]+, (uint64 )?[0-9]+, (true|false), (true|false)" \
            | sed -E "s/^'([^']*)'.*, (true|false), (true|false)$/  \1 minimized=\2 focused=\3/"
    } >> "$out/steps.txt"
    for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
        [ "$(xprop -id "$id" _NET_WM_PID 2>/dev/null | awk '{print $3}')" = "$app_pid" ] || continue
        [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
        xwd -silent -id "$id" -out "$out/$1-$id.xwd"
    done
}
click() { xdotool mousemove "$1" "$2" click "${3:-1}"; sleep 1.5; }
record 01-two-windows
click "$task_x" "$task_y"; record 02-click-a
click "$task_x" "$task_y"; record 03-click-a-again
click "$task_x" "$task_y"; record 04-click-a-third
"$app" --shell-action alt-tab-forward >>"$out/app.log" 2>&1; sleep 1.5; record 05-alt-tab-open
"$app" --shell-action alt-tab-commit >>"$out/app.log" 2>&1; sleep 1.5; record 06-alt-tab-commit
click "$task_x" "$task_b_y" 3; record 07-jump-list-b
click "$close_x" "$close_y"; sleep 1; record 08-closed-b
gdbus call --session --dest io.github.damody.SuperDesktop.Windows --object-path /io/github/damody/SuperDesktop/Windows \
    --method io.github.damody.SuperDesktop.Windows1.List > "$out/list-after-close.txt" 2>&1
for pid in "$fixture_a" "$fixture_b"; do [ -d "/proc/$pid" ] && echo "alive $pid" || echo "gone $pid"; done >> "$out/list-after-close.txt"
kill "$fixture_a" "$fixture_b" 2>/dev/null
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
