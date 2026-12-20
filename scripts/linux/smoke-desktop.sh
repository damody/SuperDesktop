#!/usr/bin/env bash
# Desktop scenario, run inside headless-session.sh (x11 mode):
#   SUPEREXPLORER_PATH=<SuperExplorer binary> \
#   scripts/linux/headless-session.sh x11 scripts/linux/smoke-desktop.sh <out-dir>
# Puts a folder and two files on the isolated ~/Desktop, then: double-clicks
# renames note.txt and deletes report.md (to the trash) from the context menu,
# double-clicks the folder (opens SuperExplorer there) and opens System
# performance from the taskbar menu. Results (files, trash, windows) are written to result.txt.
# Icon centres follow the desktop grid: SD_ICON_X and SD_ICON_ROW_Y (first row
# centre) with SD_ICON_STEP between rows; SuperExplorer's shortcut is row 0.
set -uo pipefail
out="${1:?out dir}"
app="${SD_APP:-$(dirname "$0")/../../../SuperDesktop-host/target/release/superdesktop-app}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
desktop="$HOME/Desktop"
rm -rf "$desktop" "$XDG_DATA_HOME/Trash"
mkdir -p "$desktop/Docs"
echo hello > "$desktop/note.txt"
echo report > "$desktop/report.md"
icon_x="${SD_ICON_X:-60}"; row0="${SD_ICON_ROW_Y:-40}"; step="${SD_ICON_STEP:-115}"
origin_y=0
row() { echo $(( origin_y + row0 + $1 * step )); }
# The desktop surface is the app's largest window; in the verification surface
# it is an ordinary window placed below GNOME's top bar.
desktop_origin() {
    local best=0 id area
    desktop_window=
    for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
        [ "$(xprop -id "$id" _NET_WM_PID 2>/dev/null | awk '{print $3}')" = "$app_pid" ] || continue
        [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
        area=$(( $(xwininfo -id "$id" | awk '/Width/ {print $2}') * $(xwininfo -id "$id" | awk '/Height/ {print $2}') ))
        if [ "$area" -gt "$best" ]; then
            best=$area
            origin_y="$(xwininfo -id "$id" | awk '/Absolute upper-left Y/ {print $4}')"
            desktop_window=$id
        fi
    done
}
capture() { xwd -silent -root -display "${SD_SCREENSHOT_DISPLAY:?x11 mode}" -out "$out/$1.xwd"; }
SUPERDESKTOP_VERIFICATION_SURFACE=desktop "$app" --verification-capture-ms 20000 >"$out/app-keyboard.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-10}"
desktop_origin
# The verification surface is not managed by the window manager, so a click
# does not move keyboard focus to it; hand it focus explicitly.
[ -n "$desktop_window" ] && xdotool windowfocus --sync "$desktop_window"
capture 01-desktop
# Delete from the context menu (entries below the pointer: Open, Rename +68,
# Delete +110), then rename with a click and F2.
xdotool mousemove "$icon_x" "$(row 3)" click 3; sleep 1
capture 02-context-menu
xdotool mousemove $(( icon_x + 40 )) $(( $(row 3) + 110 )) click 1; sleep 3
capture 03-deleted
xdotool mousemove "$icon_x" "$(row 2)" click 1; sleep 1
xdotool key F2; sleep 1
# The rename field has no select-all; clear "note.txt" with Backspace.
xdotool key --repeat 8 --delay 50 BackSpace; xdotool type --delay 60 "renamed.txt"; xdotool key Return; sleep 2
capture 04-rename
wait "$app_pid"
"$app" --verification-capture-ms "${SD_SMOKE_MS:-50000}" --shell >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-10}"
desktop_origin
xdotool mousemove "$icon_x" "$(row 1)" click --repeat 2 --delay 80 1; sleep 15
capture 05-folder-opened
explorer_windows="$(for id in $(xprop -root _NET_CLIENT_LIST | grep -oE '0x[0-9a-f]+'); do xprop -id "$id" WM_CLASS _NET_WM_NAME 2>/dev/null | tr '\n' ' '; echo; done | grep -i explorer)"
xdotool key Escape; sleep 1
height="$(xwininfo -root | awk '/Height/ {print $2}')"
xdotool mousemove 700 $(( height - 60 )) click 3; sleep 2
capture 06-taskbar-menu
xdotool mousemove 700 $(( height - 177 )) click 1; sleep 4
capture 07-system-performance
# Tabs of the performance window, which GNOME places at the top-left corner.
xdotool mousemove 195 139 click 1; sleep 3
capture 08-process-memory
xdotool mousemove 327 139 click 1; sleep 5
capture 09-disk-usage
{
    echo "desktop: $(ls "$desktop" | tr '\n' ' ')"
    echo "trash files: $(ls "$XDG_DATA_HOME/Trash/files" 2>/dev/null | tr '\n' ' ')"
    echo "trash info: $(cat "$XDG_DATA_HOME"/Trash/info/*.trashinfo 2>/dev/null | tr '\n' ' ')"
    echo "explorer windows: $explorer_windows"
} > "$out/result.txt"
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
