#!/usr/bin/env bash
# System status, tray, notification and progress scenario, run inside
# headless-session.sh (x11 mode gives whole-screen captures):
#   scripts/linux/headless-session.sh x11 scripts/linux/smoke-status.sh <out-dir>
# Needs scripts/linux/tools/build.sh (sni-fixture). Steps: a tray item
# registers; an xclock started as the "Smoke Clock" desktop entry gets Unity
# LauncherEntry progress and urgency; notify-send posts a notification; then
# the tray icon and the network, volume and clock buttons are clicked and the
# notification centre is opened.
# SD_TRAY_X and the *_X button centres are the click targets on the bottom row.
set -uo pipefail
out="${1:?out dir}"
here="$(dirname "$0")"
app="${SD_APP:-$here/../../../SuperDesktop-host/target/release/superdesktop-app}"
tools="${SD_TOOLS:-$here/../../../SuperDesktop-host/tools-target/release}"
mkdir -p "$out"
export SUPERDESKTOP_ACTION_TRACE="$out/trace.log"
: > "$SUPERDESKTOP_ACTION_TRACE"
height="$(xwininfo -root | awk '/Height/ {print $2}')"; width="$(xwininfo -root | awk '/Width/ {print $2}')"
row_y="${SD_STATUS_Y:-$(( height - 40 ))}"
capture() {
    if [ -n "${SD_SCREENSHOT_DISPLAY:-}" ]; then
        xwd -silent -root -display "$SD_SCREENSHOT_DISPLAY" -out "$out/$1.xwd"
    else
        for id in $(xwininfo -root -tree | grep -oE '^ +0x[0-9a-f]+' | tr -d ' '); do
            [ "$(xprop -id "$id" _NET_WM_PID 2>/dev/null | awk '{print $3}')" = "$app_pid" ] || continue
            [ "$(xwininfo -id "$id" | awk -F': ' '/Map State/ {print $2}')" = IsViewable ] || continue
            xwd -silent -id "$id" -out "$out/$1-$id.xwd"
        done
    fi
}
click() { xdotool mousemove "$1" "$2" click 1; sleep 2; }
entry="$XDG_DATA_HOME/applications/superdesktop-smoke-clock.desktop"
mkdir -p "$(dirname "$entry")"
printf '[Desktop Entry]\nType=Application\nName=Smoke Clock\nExec=xclock -update 1\nIcon=org.gnome.clocks\n' > "$entry"

"$app" --verification-capture-ms "${SD_SMOKE_MS:-58000}" --shell >"$out/app.log" 2>&1 &
app_pid=$!
sleep "${SD_SMOKE_SETTLE:-8}"
"$tools/sni-fixture" "$out/sni-events.log" 2>"$out/sni-fixture.log" & sni=$!
GIO_LAUNCHED_DESKTOP_FILE="$entry" GIO_LAUNCHED_DESKTOP_FILE_PID=$$ xclock -update 1 & clock=$!
sleep 4
gdbus emit --session --object-path /com/canonical/unity/launcherentry/1 \
    --signal com.canonical.Unity.LauncherEntry.Update "application://superdesktop-smoke-clock.desktop" \
    "{'progress': <0.6>, 'progress-visible': <true>, 'urgent': <true>, 'count': <int64 3>, 'count-visible': <true>}"
notify-send --app-name "Smoke Test" "SuperDesktop smoke" "Notification body from notify-send" 2>>"$out/notify.log"
sleep 4
capture 01-tray-progress-notification
click "${SD_TRAY_X:-$(( width - 260 ))}" "$row_y"; capture 02-tray-clicked
click "${SD_NETWORK_X:-$(( width - 190 ))}" "$row_y"; capture 03-network-flyout
xdotool key Escape; sleep 1
click "${SD_VOLUME_X:-$(( width - 160 ))}" "$row_y"; capture 04-volume-flyout
xdotool key Escape; sleep 1
click "${SD_CLOCK_X:-$(( width - 64 ))}" "$row_y"; capture 05-clock-flyout
xdotool key Escape; sleep 1
"$app" --shell-action notifications >>"$out/app.log" 2>&1; sleep 2; capture 06-notifications
xdotool key Escape; sleep 1
kill "$sni" "$clock" 2>/dev/null
wait "$app_pid"; echo "app exit=$?" >> "$out/app.log"
