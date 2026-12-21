//! Keyboard focus for SuperDesktop's override-redirect pop-ups (Start).
//!
//! The window manager does not manage an override-redirect window, so opening
//! Start leaves the manager's focus on the previous window: on GNOME Wayland
//! the keyboard stays with that window, and clicking it again changes nothing,
//! so Start never learns that it lost focus. Before Start opens, the manager is
//! asked to focus SuperDesktop's own taskbar (a managed dock); Start is then
//! handed to the manager (see `manage`) and activated, and a click on any other
//! window moves the focus away, which closes Start. Closing Start with Escape or the Start toggle
//! hands the focus back to the previous window.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::gnome_windows;
use crate::x11;

/// How long the window manager gets to focus the taskbar.
const FOCUS_WAIT: Duration = Duration::from_millis(300);
/// A Start toggle this soon after Start closed on focus loss belongs to the
/// same click or key press (the Start button, Super) and must not reopen it.
const TOGGLE_AFTER_FOCUS_LOSS: Duration = Duration::from_millis(400);

static PREVIOUS: Mutex<Previous> = Mutex::new(Previous::None);
static CLOSED_ON_FOCUS_LOSS: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Previous {
    None,
    X11(u32),
    Gnome(u64),
}

/// Moves the window manager's focus to SuperDesktop's taskbar before Start
/// opens and remembers the window that had it.
pub fn begin() {
    let Ok(connection) = x11::connection() else {
        return;
    };
    let previous = match gnome_windows::windows() {
        Some(windows) => windows
            .iter()
            .find(|window| window.focused)
            .map_or(Previous::None, |window| match u32::try_from(window.x11_window) {
                Ok(x11) if x11 != 0 => Previous::X11(x11),
                _ => Previous::Gnome(window.id),
            }),
        None => connection.active_window().map_or(Previous::None, Previous::X11),
    };
    set_previous(previous);
    let Some(dock) = own_dock(connection) else {
        return;
    };
    if connection.active_window() != Some(dock) && connection.activate(dock).is_ok() {
        let deadline = Instant::now() + FOCUS_WAIT;
        while connection.active_window() != Some(dock) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Hands the opened pop-up to the window manager. An override-redirect window
/// can take the X input focus, but GNOME on Wayland then drops the keyboard
/// focus altogether, so typing would reach no window.
pub fn manage(hwnd_identity: isize) -> Result<(), String> {
    x11::connection()?.make_managed_popup(x11::window_id(hwnd_identity)?)
}

/// Gives the focus back to the window that had it before Start opened.
pub fn restore() {
    match take_previous() {
        Previous::None => {}
        Previous::X11(window) => {
            if let Ok(connection) = x11::connection() {
                let _ = connection.activate(window);
            }
        }
        Previous::Gnome(id) => {
            let _ = gnome_windows::call("Activate", id);
        }
    }
}

/// Forgets the previous window: a program launched from Start takes the
/// focus itself.
pub fn forget() {
    take_previous();
}

/// Records that Start closed because another window took the focus.
pub fn note_closed_on_focus_loss() {
    take_previous();
    if let Ok(mut closed) = CLOSED_ON_FOCUS_LOSS.lock() {
        *closed = Some(Instant::now());
    }
}

/// Whether a Start toggle arriving now follows a close on focus loss.
pub fn closed_on_focus_loss_recently() -> bool {
    CLOSED_ON_FOCUS_LOSS
        .lock()
        .ok()
        .and_then(|closed| *closed)
        .is_some_and(|closed| closed.elapsed() < TOGGLE_AFTER_FOCUS_LOSS)
}

fn own_dock(connection: &x11::X11) -> Option<u32> {
    let dock = connection.atom("_NET_WM_WINDOW_TYPE_DOCK").ok()?;
    let pid = std::process::id();
    connection
        .client_list()
        .into_iter()
        .find(|window| connection.pid(*window) == Some(pid) && connection.window_types(*window).contains(&dock))
}

fn set_previous(previous: Previous) {
    if let Ok(mut slot) = PREVIOUS.lock() {
        *slot = previous;
    }
}

fn take_previous() -> Previous {
    PREVIOUS
        .lock()
        .map(|mut slot| std::mem::replace(&mut *slot, Previous::None))
        .unwrap_or(Previous::None)
}
