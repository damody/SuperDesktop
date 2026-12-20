//! Client of the SuperDesktop GNOME Shell extension
//! (`gnome-extension/superdesktop-windows@damody.github.io`), which lists
//! and controls Wayland windows: mutter has no foreign-toplevel protocol, so
//! on GNOME Wayland they are invisible to EWMH. X11 windows come from EWMH.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;

const BUS_NAME: &str = "io.github.damody.SuperDesktop.Windows";
const OBJECT_PATH: &str = "/io/github/damody/SuperDesktop/Windows";
const INTERFACE: &str = "io.github.damody.SuperDesktop.Windows1";
/// How long an absent extension is remembered before asking the bus again.
const ABSENT_RECHECK: Duration = Duration::from_secs(5);

/// Task window identities at or above this value are extension window ids
/// offset by it; X11 window ids are 32-bit.
pub(crate) const IDENTITY_BASE: isize = 1 << 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GnomeWindow {
    pub id: u64,
    pub title: String,
    pub wm_class: String,
    pub app_id: String,
    pub pid: u32,
    /// Non-zero for an X11 window (its client window id).
    pub x11_window: u64,
    pub minimized: bool,
    pub focused: bool,
    pub skip_taskbar: bool,
    pub demands_attention: bool,
    pub fullscreen: bool,
    /// -1 when the window is on every workspace.
    pub workspace: i32,
    pub frame: (i32, i32, i32, i32),
}

type WireWindow = (u64, String, String, String, u32, u64, bool, bool, bool, bool, bool, i32, (i32, i32, i32, i32));

impl From<WireWindow> for GnomeWindow {
    fn from(wire: WireWindow) -> Self {
        let (id, title, wm_class, app_id, pid, x11_window, minimized, focused, skip_taskbar, demands_attention, fullscreen, workspace, frame) =
            wire;
        Self {
            id,
            title,
            wm_class,
            app_id,
            pid,
            x11_window,
            minimized,
            focused,
            skip_taskbar,
            demands_attention,
            fullscreen,
            workspace,
            frame,
        }
    }
}

impl GnomeWindow {
    pub(crate) fn identity(&self) -> isize {
        IDENTITY_BASE.saturating_add(isize::try_from(self.id).unwrap_or(0))
    }
}

pub(crate) fn extension_window_id(identity: isize) -> Option<u64> {
    (identity >= IDENTITY_BASE).then(|| (identity - IDENTITY_BASE) as u64)
}

fn connection() -> Option<&'static Connection> {
    static CONNECTION: OnceLock<Option<Connection>> = OnceLock::new();
    CONNECTION.get_or_init(|| Connection::session().ok()).as_ref()
}

/// Whether the extension is running, remembered briefly while it is absent so
/// the taskbar's frequent refreshes stay cheap.
fn available(connection: &Connection) -> bool {
    static ABSENT_SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut absent_since) = ABSENT_SINCE.lock() else {
        return false;
    };
    if absent_since.is_some_and(|since| since.elapsed() < ABSENT_RECHECK) {
        return false;
    }
    let present = zbus::blocking::fdo::DBusProxy::new(connection)
        .ok()
        .zip(zbus::names::BusName::try_from(BUS_NAME).ok())
        .and_then(|(proxy, name)| proxy.name_has_owner(name).ok())
        .unwrap_or(false);
    *absent_since = (!present).then(Instant::now);
    present
}

/// Windows in most-recently-used order, or `None` without the extension.
pub(crate) fn windows() -> Option<Vec<GnomeWindow>> {
    let connection = connection()?;
    if !available(connection) {
        return None;
    }
    let reply = connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "List", &())
        .ok()?;
    let wire: Vec<WireWindow> = reply.body().deserialize().ok()?;
    Some(wire.into_iter().map(GnomeWindow::from).collect())
}

pub(crate) fn window(id: u64) -> Option<GnomeWindow> {
    windows()?.into_iter().find(|window| window.id == id)
}

/// A startup id GNOME Shell honours as a focus grant for a program about to be
/// launched (from the desktop file at `desktop_file`, when known). Without it
/// mutter's focus-stealing prevention keeps the program, or the running
/// instance it hands off to, behind the focused window.
pub(crate) fn launch_token(desktop_file: Option<&std::path::Path>) -> Option<String> {
    let connection = connection()?;
    if !available(connection) {
        return None;
    }
    let path = desktop_file.and_then(std::path::Path::to_str).unwrap_or_default();
    let reply = connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), "LaunchToken", &(path,))
        .ok()?;
    let token: String = reply.body().deserialize().ok()?;
    (!token.is_empty()).then_some(token)
}

pub(crate) fn call(method: &str, id: u64) -> Result<(), String> {
    let connection = connection().ok_or("session-bus-unavailable")?;
    connection
        .call_method(Some(BUS_NAME), OBJECT_PATH, Some(INTERFACE), method, &(id,))
        .map(|_| ())
        .map_err(|error| format!("gnome-window-{method}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_identities_stay_clear_of_x11_window_ids() {
        let window = GnomeWindow::from((7, "t".into(), "c".into(), "a.desktop".into(), 9, 0, false, true, false, false, false, 0, (0, 0, 1, 1)));
        assert_eq!(extension_window_id(window.identity()), Some(7));
        assert_eq!(extension_window_id(u32::MAX as isize), None);
    }
}
