//! Linux counterpart of `platform-win::common::appbar_shell_hook`.
//!
//! The AppBar reservation becomes EWMH struts on the dock window, and Shell
//! Hook notifications are synthesized from window-list changes observed by
//! `taskbar::TaskWindowInventory` (activation, destruction, urgency).

use std::collections::VecDeque;
use std::sync::Mutex;

use settings_store::TaskbarEdge;

use crate::x11;

/// Same codes as the Win32 Shell Hook so shared consumers stay unchanged.
pub(crate) const HSHELL_WINDOWDESTROYED: u32 = 2;
pub(crate) const HSHELL_WINDOWACTIVATED: u32 = 4;
pub(crate) const HSHELL_FLASH: u32 = 0x8006;

const SHELL_HOOK_QUEUE_CAPACITY: usize = 256;

static SHELL_HOOK_EVENTS: Mutex<VecDeque<OwnedShellHookEvent>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnedShellHookEvent {
    pub code: u32,
    pub hwnd_identity: isize,
    pub process_id: u32,
    pub session_id: u32,
}

/// Queues a synthesized event; duplicates are coalesced and the queue is bounded.
pub(crate) fn enqueue_shell_hook_event(event: OwnedShellHookEvent) {
    let Ok(mut events) = SHELL_HOOK_EVENTS.lock() else {
        return;
    };
    if events.contains(&event) {
        return;
    }
    if events.len() >= SHELL_HOOK_QUEUE_CAPACITY {
        events.pop_front();
    }
    events.push_back(event);
}

/// GNOME's cursor blink time doubles as the attention flash cadence.
pub fn system_attention_cadence_ms() -> u32 {
    crate::util::output_with_timeout(
        "gsettings",
        ["get", "org.gnome.desktop.interface", "cursor-blink-time"],
        std::time::Duration::from_millis(300),
    )
    .and_then(|value| value.trim().trim_start_matches("int32 ").parse::<u32>().ok())
    // GNOME stores a full on/off cycle; Windows' caret blink time is one phase.
    .map(|cycle| cycle / 2)
    .filter(|value| (100..=5_000).contains(value))
    .unwrap_or(500)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapabilityTeardown {
    pub appbar_removed: bool,
    pub shell_hook_unregistered: bool,
}

/// Lease over a GPUI-owned dock window. Dropping it removes the struts.
pub struct ControlledShellCapability {
    window: isize,
    appbar_registered: bool,
    shell_hook_registered: bool,
}

impl ControlledShellCapability {
    pub fn owns_window(&self, hwnd_identity: isize) -> bool {
        self.window == hwnd_identity
    }

    pub const fn appbar_registered(&self) -> bool {
        self.appbar_registered
    }

    pub fn attach_controlled_window(hwnd: isize) -> Result<Self, &'static str> {
        if hwnd == 0 {
            return Err("controlled-hwnd-null");
        }
        Ok(Self {
            window: hwnd,
            appbar_registered: false,
            shell_hook_registered: false,
        })
    }

    /// Struts need a window manager; report unavailability without one.
    pub fn register_appbar(&mut self) -> Result<(), &'static str> {
        let connection = x11::connection().map_err(|_| "appbar-unavailable")?;
        if connection.cardinals(connection.root, "_NET_SUPPORTED").is_empty() {
            return Err("appbar-no-window-manager");
        }
        self.appbar_registered = true;
        Ok(())
    }

    pub fn remove_appbar(&mut self) -> Result<bool, &'static str> {
        if !self.appbar_registered {
            return Ok(false);
        }
        let connection = x11::connection().map_err(|_| "appbar-unavailable")?;
        let window = x11::window_id(self.window).map_err(|_| "appbar-window")?;
        let rect = connection.geometry(window).map_err(|_| "appbar-window")?;
        connection
            .set_struts(window, rect, x11::Strut::Bottom, 0, rect)
            .map_err(|_| "appbar-remove-failed")?;
        self.appbar_registered = false;
        Ok(true)
    }

    pub fn reserve_bottom(
        &mut self,
        monitor: ScreenRect,
        thickness: i32,
    ) -> Result<ScreenRect, &'static str> {
        self.reserve_taskbar_edge(monitor, thickness, TaskbarEdge::Bottom)
    }

    pub fn reserve_taskbar_edge(
        &mut self,
        monitor: ScreenRect,
        thickness: i32,
        edge: TaskbarEdge,
    ) -> Result<ScreenRect, &'static str> {
        if !self.appbar_registered
            || thickness <= 0
            || monitor.right <= monitor.left
            || monitor.bottom <= monitor.top
        {
            return Err("appbar-reserve-precondition");
        }
        let (top, bottom) = match edge {
            TaskbarEdge::Top => (monitor.top, monitor.top.saturating_add(thickness)),
            TaskbarEdge::Bottom => (monitor.bottom.saturating_sub(thickness), monitor.bottom),
        };
        let rect = x11::Rect {
            x: monitor.left,
            y: top,
            width: monitor.right - monitor.left,
            height: bottom - top,
        };
        let connection = x11::connection().map_err(|_| "appbar-unavailable")?;
        let window = x11::window_id(self.window).map_err(|_| "appbar-window")?;
        let screen = super::taskbar::screen_rect(connection);
        connection
            .set_struts(window, rect, strut_for(edge), thickness, screen)
            .map_err(|_| "appbar-setpos-failed")?;
        Ok(ScreenRect {
            left: monitor.left,
            top,
            right: monitor.right,
            bottom,
        })
    }

    /// Window events are synthesized by the task-window inventory; there is
    /// no message to register. The returned id is informational only.
    pub fn register_shell_hook(&mut self) -> Result<u32, &'static str> {
        self.shell_hook_registered = true;
        Ok(0)
    }

    pub fn drain_shell_hook_events() -> Vec<OwnedShellHookEvent> {
        SHELL_HOOK_EVENTS
            .lock()
            .map(|mut events| events.drain(..).collect())
            .unwrap_or_default()
    }

    pub fn teardown(&mut self) -> CapabilityTeardown {
        let shell_hook_unregistered = std::mem::take(&mut self.shell_hook_registered);
        CapabilityTeardown {
            appbar_removed: self.remove_appbar().unwrap_or(false),
            shell_hook_unregistered,
        }
    }
}

pub(crate) fn strut_for(edge: TaskbarEdge) -> x11::Strut {
    match edge {
        TaskbarEdge::Top => x11::Strut::Top,
        TaskbarEdge::Bottom => x11::Strut::Bottom,
    }
}

impl Drop for ControlledShellCapability {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_hook_queue_coalesces_and_is_bounded() {
        let _ = ControlledShellCapability::drain_shell_hook_events();
        let event = OwnedShellHookEvent { code: HSHELL_FLASH, hwnd_identity: 7, process_id: 1, session_id: 1 };
        enqueue_shell_hook_event(event);
        enqueue_shell_hook_event(event);
        for index in 0..SHELL_HOOK_QUEUE_CAPACITY + 10 {
            enqueue_shell_hook_event(OwnedShellHookEvent { hwnd_identity: 100 + index as isize, ..event });
        }
        let drained = ControlledShellCapability::drain_shell_hook_events();
        assert_eq!(drained.len(), SHELL_HOOK_QUEUE_CAPACITY);
        assert!(ControlledShellCapability::drain_shell_hook_events().is_empty());
    }

    #[test]
    fn attention_cadence_is_bounded() {
        assert!((100..=5_000).contains(&system_attention_cadence_ms()));
    }
}
