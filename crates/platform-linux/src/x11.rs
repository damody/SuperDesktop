//! EWMH/ICCCM helpers over a private X11 connection.
//!
//! SuperDesktop's GPUI windows and all task windows are addressed by XID.
//! Every call uses a lazily opened, process-wide connection; when no X
//! display is reachable the helpers return errors and callers degrade.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _,
    EventMask, PropMode, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub(crate) struct X11 {
    pub(crate) conn: RustConnection,
    pub(crate) root: Window,
    atoms: Mutex<HashMap<&'static str, u32>>,
}

pub(crate) type X11Result<T> = Result<T, String>;

fn error(context: &str, value: impl std::fmt::Debug) -> String {
    format!("x11-{context}: {value:?}")
}

/// The shared connection, or an error when there is no X display.
pub(crate) fn connection() -> X11Result<&'static X11> {
    static CONNECTION: OnceLock<Option<X11>> = OnceLock::new();
    CONNECTION
        .get_or_init(|| {
            std::env::var_os("DISPLAY")?;
            let (conn, screen) = x11rb::connect(None).ok()?;
            let root = conn.setup().roots.get(screen)?.root;
            Some(X11 {
                conn,
                root,
                atoms: Mutex::new(HashMap::new()),
            })
        })
        .as_ref()
        .ok_or_else(|| "x11-unavailable".to_owned())
}

/// Serializes multi-request sequences that must not interleave.
pub(crate) fn sequence_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Rect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MonitorInfo {
    pub(crate) name: String,
    pub(crate) primary: bool,
    pub(crate) bounds: Rect,
    pub(crate) millimeters: (u32, u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Strut {
    Bottom,
    Top,
}

impl X11 {
    pub(crate) fn atom(&self, name: &'static str) -> X11Result<u32> {
        if let Some(atom) = self.atoms.lock().ok().and_then(|atoms| atoms.get(name).copied()) {
            return Ok(atom);
        }
        let atom = self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(|value| error("intern", value))?
            .reply()
            .map_err(|value| error("intern", value))?
            .atom;
        if let Ok(mut atoms) = self.atoms.lock() {
            atoms.insert(name, atom);
        }
        Ok(atom)
    }

    fn property(&self, window: Window, name: &'static str, kind: u32) -> X11Result<x11rb::protocol::xproto::GetPropertyReply> {
        let property = self.atom(name)?;
        self.conn
            .get_property(false, window, property, kind, 0, 1 << 24)
            .map_err(|value| error("get-property", value))?
            .reply()
            .map_err(|value| error("get-property", value))
    }

    pub(crate) fn cardinals(&self, window: Window, name: &'static str) -> Vec<u32> {
        self.property(window, name, AtomEnum::ANY.into())
            .ok()
            .and_then(|reply| reply.value32().map(Iterator::collect))
            .unwrap_or_default()
    }

    pub(crate) fn string_property(&self, window: Window, name: &'static str) -> Option<String> {
        self.property(window, name, AtomEnum::ANY.into())
            .ok()
            .filter(|reply| !reply.value.is_empty())
            .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
    }

    pub(crate) fn cardinal(&self, window: Window, name: &'static str) -> Option<u32> {
        self.cardinals(window, name).first().copied()
    }

    pub(crate) fn atoms_of(&self, window: Window, name: &'static str) -> Vec<u32> {
        self.cardinals(window, name)
    }

    /// `_NET_WM_NAME` (UTF-8), falling back to `WM_NAME`.
    pub(crate) fn title(&self, window: Window) -> String {
        let utf8 = self.atom("UTF8_STRING").unwrap_or(0);
        if let Ok(reply) = self.property(window, "_NET_WM_NAME", utf8)
            && !reply.value.is_empty()
        {
            return String::from_utf8_lossy(&reply.value).into_owned();
        }
        self.property(window, "WM_NAME", AtomEnum::ANY.into())
            .map(|reply| String::from_utf8_lossy(&reply.value).into_owned())
            .unwrap_or_default()
    }

    /// `WM_CLASS` as (instance, class).
    pub(crate) fn class(&self, window: Window) -> (String, String) {
        let value = self
            .property(window, "WM_CLASS", AtomEnum::STRING.into())
            .map(|reply| reply.value)
            .unwrap_or_default();
        let mut parts = value
            .split(|byte| *byte == 0)
            .map(|part| String::from_utf8_lossy(part).into_owned());
        (parts.next().unwrap_or_default(), parts.next().unwrap_or_default())
    }

    pub(crate) fn client_list(&self) -> Vec<Window> {
        let stacking = self.cardinals(self.root, "_NET_CLIENT_LIST");
        if stacking.is_empty() {
            self.cardinals(self.root, "_NET_CLIENT_LIST_STACKING")
        } else {
            stacking
        }
    }

    pub(crate) fn active_window(&self) -> Option<Window> {
        self.cardinal(self.root, "_NET_ACTIVE_WINDOW").filter(|window| *window != 0)
    }

    pub(crate) fn has_state(&self, window: Window, state: &'static str) -> bool {
        self.atom(state)
            .is_ok_and(|atom| self.atoms_of(window, "_NET_WM_STATE").contains(&atom))
    }

    pub(crate) fn window_types(&self, window: Window) -> Vec<u32> {
        self.atoms_of(window, "_NET_WM_WINDOW_TYPE")
    }

    /// ICCCM `WM_STATE` IconicState (3) or `_NET_WM_STATE_HIDDEN`.
    pub(crate) fn minimized(&self, window: Window) -> bool {
        if self.has_state(window, "_NET_WM_STATE_HIDDEN") {
            return true;
        }
        self.atom("WM_STATE")
            .ok()
            .and_then(|kind| self.property(window, "WM_STATE", kind).ok())
            .and_then(|reply| reply.value32().and_then(|mut values| values.next()))
            == Some(3)
    }

    pub(crate) fn transient_for(&self, window: Window) -> Option<Window> {
        self.property(window, "WM_TRANSIENT_FOR", AtomEnum::WINDOW.into())
            .ok()
            .and_then(|reply| reply.value32().and_then(|mut values| values.next()))
            .filter(|parent| *parent != 0 && *parent != self.root)
    }

    pub(crate) fn pid(&self, window: Window) -> Option<u32> {
        self.cardinal(window, "_NET_WM_PID").filter(|pid| *pid != 0)
    }

    pub(crate) fn desktop_of(&self, window: Window) -> Option<u32> {
        self.cardinal(window, "_NET_WM_DESKTOP")
    }

    pub(crate) fn current_desktop(&self) -> Option<u32> {
        self.cardinal(self.root, "_NET_CURRENT_DESKTOP")
    }

    pub(crate) fn desktop_count(&self) -> Option<u32> {
        self.cardinal(self.root, "_NET_NUMBER_OF_DESKTOPS")
    }

    /// Largest `_NET_WM_ICON` image no bigger than `edge` (else the smallest
    /// larger one), as RGBA.
    pub(crate) fn icon(&self, window: Window, edge: u32) -> Option<(u32, u32, Vec<u8>)> {
        let values = self.cardinals(window, "_NET_WM_ICON");
        let mut index = 0;
        let mut best: Option<(u32, u32, usize)> = None;
        while index + 2 <= values.len() {
            let (width, height) = (values[index], values[index + 1]);
            let pixels = (width as usize).checked_mul(height as usize)?;
            if width == 0 || height == 0 || index + 2 + pixels > values.len() {
                break;
            }
            let better = match best {
                None => true,
                Some((best_width, _, _)) => {
                    let fits = width <= edge;
                    let best_fits = best_width <= edge;
                    (fits && (!best_fits || width > best_width)) || (!fits && !best_fits && width < best_width)
                }
            };
            if better {
                best = Some((width, height, index + 2));
            }
            index += 2 + pixels;
        }
        let (width, height, start) = best?;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for argb in &values[start..start + width as usize * height as usize] {
            let [b, g, r, a] = argb.to_le_bytes();
            rgba.extend_from_slice(&[r, g, b, a]);
        }
        Some((width, height, rgba))
    }

    /// Frame-independent geometry relative to the root window.
    pub(crate) fn geometry(&self, window: Window) -> X11Result<Rect> {
        let geometry = self
            .conn
            .get_geometry(window)
            .map_err(|value| error("geometry", value))?
            .reply()
            .map_err(|value| error("geometry", value))?;
        let translated = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .map_err(|value| error("translate", value))?
            .reply()
            .map_err(|value| error("translate", value))?;
        Ok(Rect {
            x: translated.dst_x.into(),
            y: translated.dst_y.into(),
            width: geometry.width.into(),
            height: geometry.height.into(),
        })
    }

    pub(crate) fn pointer(&self) -> X11Result<(i32, i32, Window)> {
        let reply = self
            .conn
            .query_pointer(self.root)
            .map_err(|value| error("pointer", value))?
            .reply()
            .map_err(|value| error("pointer", value))?;
        Ok((reply.root_x.into(), reply.root_y.into(), reply.child))
    }

    pub(crate) fn monitors(&self) -> X11Result<Vec<MonitorInfo>> {
        let reply = self
            .conn
            .randr_get_monitors(self.root, true)
            .map_err(|value| error("monitors", value))?
            .reply()
            .map_err(|value| error("monitors", value))?;
        Ok(reply
            .monitors
            .iter()
            .map(|monitor| MonitorInfo {
                name: self
                    .conn
                    .get_atom_name(monitor.name)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                    .unwrap_or_else(|| format!("monitor-{}", monitor.name)),
                primary: monitor.primary,
                bounds: Rect {
                    x: monitor.x.into(),
                    y: monitor.y.into(),
                    width: monitor.width.into(),
                    height: monitor.height.into(),
                },
                millimeters: (monitor.width_in_millimeters, monitor.height_in_millimeters),
            })
            .collect())
    }

    /// `_NET_WORKAREA` for the current desktop.
    pub(crate) fn work_area(&self) -> Option<Rect> {
        let values = self.cardinals(self.root, "_NET_WORKAREA");
        let desktop = self.current_desktop().unwrap_or(0) as usize;
        let chunk = values.chunks_exact(4).nth(desktop).or_else(|| values.chunks_exact(4).next())?;
        Some(Rect {
            x: chunk[0] as i32,
            y: chunk[1] as i32,
            width: chunk[2] as i32,
            height: chunk[3] as i32,
        })
    }

    pub(crate) fn send_root_message(&self, window: Window, kind: &'static str, data: [u32; 5]) -> X11Result<()> {
        let kind = self.atom(kind)?;
        let event = ClientMessageEvent::new(32, window, kind, data);
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .map_err(|value| error("send-event", value))?;
        self.conn.flush().map_err(|value| error("flush", value))
    }

    /// `_NET_WM_STATE` add (1) / remove (0) / toggle (2) for up to two states.
    pub(crate) fn change_state(&self, window: Window, action: u32, first: &'static str, second: Option<&'static str>) -> X11Result<()> {
        let first = self.atom(first)?;
        let second = second.map(|name| self.atom(name)).transpose()?.unwrap_or(0);
        self.send_root_message(window, "_NET_WM_STATE", [action, first, second, 2, 0])
    }

    pub(crate) fn activate(&self, window: Window) -> X11Result<()> {
        // Source indication 2 = pager/taskbar; timestamp 0 = current time.
        self.send_root_message(window, "_NET_ACTIVE_WINDOW", [2, 0, 0, 0, 0])
    }

    pub(crate) fn minimize(&self, window: Window) -> X11Result<()> {
        // ICCCM WM_CHANGE_STATE with IconicState.
        self.send_root_message(window, "WM_CHANGE_STATE", [3, 0, 0, 0, 0])
    }

    pub(crate) fn close(&self, window: Window) -> X11Result<()> {
        self.send_root_message(window, "_NET_CLOSE_WINDOW", [0, 2, 0, 0, 0])
    }

    pub(crate) fn move_to_desktop(&self, window: Window, desktop: u32) -> X11Result<()> {
        self.send_root_message(window, "_NET_WM_DESKTOP", [desktop, 2, 0, 0, 0])
    }

    fn set_atoms(&self, window: Window, property: &'static str, values: &[&'static str]) -> X11Result<()> {
        let property = self.atom(property)?;
        let values = values.iter().map(|name| self.atom(name)).collect::<X11Result<Vec<_>>>()?;
        self.conn
            .change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, &values)
            .map_err(|value| error("change-property", value))?;
        Ok(())
    }

    fn set_cardinals(&self, window: Window, property: &'static str, values: &[u32]) -> X11Result<()> {
        let property = self.atom(property)?;
        self.conn
            .change_property32(PropMode::REPLACE, window, property, AtomEnum::CARDINAL, values)
            .map_err(|value| error("change-property", value))?;
        Ok(())
    }

    /// Turns an (override-redirect) GPUI window into a managed dock that
    /// reserves `thickness` pixels on `edge` of `monitor`, then places it.
    pub(crate) fn make_dock(&self, window: Window, rect: Rect, edge: Strut, thickness: i32, screen: Rect) -> X11Result<()> {
        let _guard = sequence_lock();
        let was_override = self
            .conn
            .get_window_attributes(window)
            .map_err(|value| error("attributes", value))?
            .reply()
            .map_err(|value| error("attributes", value))?
            .override_redirect;
        if was_override {
            // A window manager only manages non-override-redirect windows;
            // re-map so it adopts the window with the new attributes.
            self.conn.unmap_window(window).map_err(|value| error("unmap", value))?;
            self.conn
                .change_window_attributes(window, &ChangeWindowAttributesAux::new().override_redirect(0))
                .map_err(|value| error("attributes", value))?;
        }
        self.set_atoms(window, "_NET_WM_WINDOW_TYPE", &["_NET_WM_WINDOW_TYPE_DOCK"])?;
        self.set_atoms(
            window,
            "_NET_WM_STATE",
            &["_NET_WM_STATE_ABOVE", "_NET_WM_STATE_STICKY", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"],
        )?;
        self.set_cardinals(window, "_NET_WM_DESKTOP", &[u32::MAX])?;
        self.set_struts(window, rect, edge, thickness, screen)?;
        self.place(window, rect)?;
        if was_override {
            self.conn.map_window(window).map_err(|value| error("map", value))?;
            self.place(window, rect)?;
        }
        self.conn.flush().map_err(|value| error("flush", value))
    }

    /// Turns an override-redirect GPUI pop-up into a managed, undecorated,
    /// always-on-top window at the same place. Under XWayland the compositor
    /// only gives keyboard focus to windows it manages.
    pub(crate) fn make_managed_popup(&self, window: Window) -> X11Result<()> {
        let _guard = sequence_lock();
        let attributes = self
            .conn
            .get_window_attributes(window)
            .map_err(|value| error("attributes", value))?
            .reply()
            .map_err(|value| error("attributes", value))?;
        if !attributes.override_redirect {
            return Ok(());
        }
        let rect = self.geometry(window)?;
        let mapped = attributes.map_state != x11rb::protocol::xproto::MapState::UNMAPPED;
        if mapped {
            self.conn.unmap_window(window).map_err(|value| error("unmap", value))?;
        }
        self.conn
            .change_window_attributes(window, &ChangeWindowAttributesAux::new().override_redirect(0))
            .map_err(|value| error("attributes", value))?;
        self.set_atoms(window, "_NET_WM_WINDOW_TYPE", &["_NET_WM_WINDOW_TYPE_UTILITY"])?;
        self.set_atoms(
            window,
            "_NET_WM_STATE",
            &["_NET_WM_STATE_ABOVE", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"],
        )?;
        // _MOTIF_WM_HINTS: flags = decorations, decorations = none.
        let motif = self.atom("_MOTIF_WM_HINTS")?;
        self.conn
            .change_property32(PropMode::REPLACE, window, motif, motif, &[2, 0, 0, 0, 0])
            .map_err(|value| error("change-property", value))?;
        self.place(window, rect)?;
        if mapped {
            self.conn.map_window(window).map_err(|value| error("map", value))?;
            self.place(window, rect)?;
        }
        self.conn.flush().map_err(|value| error("flush", value))
    }

    /// `_NET_WM_STRUT_PARTIAL` relative to the whole X screen, as required.
    pub(crate) fn set_struts(&self, window: Window, rect: Rect, edge: Strut, thickness: i32, screen: Rect) -> X11Result<()> {
        let thickness = thickness.max(0) as u32;
        let mut values = [0u32; 12];
        let span_x = (rect.x.max(0) as u32, (rect.x + rect.width - 1).max(0) as u32);
        match edge {
            Strut::Bottom => {
                let reserved = (screen.y + screen.height - rect.y).max(0) as u32;
                values[3] = if thickness == 0 { 0 } else { reserved };
                values[10] = span_x.0;
                values[11] = span_x.1;
            }
            Strut::Top => {
                values[2] = if thickness == 0 { 0 } else { (rect.y + rect.height).max(0) as u32 };
                values[8] = span_x.0;
                values[9] = span_x.1;
            }
        }
        self.set_cardinals(window, "_NET_WM_STRUT_PARTIAL", &values)?;
        self.set_cardinals(window, "_NET_WM_STRUT", &values[..4])
    }

    /// Desktop-background window (`_NET_WM_WINDOW_TYPE_DESKTOP`).
    pub(crate) fn make_desktop(&self, window: Window, rect: Rect) -> X11Result<()> {
        let _guard = sequence_lock();
        let attributes = self
            .conn
            .get_window_attributes(window)
            .map_err(|value| error("attributes", value))?
            .reply()
            .map_err(|value| error("attributes", value))?;
        if attributes.override_redirect {
            self.conn.unmap_window(window).map_err(|value| error("unmap", value))?;
            self.conn
                .change_window_attributes(window, &ChangeWindowAttributesAux::new().override_redirect(0))
                .map_err(|value| error("attributes", value))?;
        }
        self.set_atoms(window, "_NET_WM_WINDOW_TYPE", &["_NET_WM_WINDOW_TYPE_DESKTOP"])?;
        self.set_atoms(
            window,
            "_NET_WM_STATE",
            &["_NET_WM_STATE_BELOW", "_NET_WM_STATE_STICKY", "_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"],
        )?;
        self.set_cardinals(window, "_NET_WM_DESKTOP", &[u32::MAX])?;
        self.place(window, rect)?;
        if attributes.override_redirect {
            self.conn.map_window(window).map_err(|value| error("map", value))?;
        }
        self.conn
            .configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::BELOW))
            .map_err(|value| error("stack", value))?;
        self.conn.flush().map_err(|value| error("flush", value))
    }

    pub(crate) fn place(&self, window: Window, rect: Rect) -> X11Result<()> {
        self.conn
            .configure_window(
                window,
                &ConfigureWindowAux::new()
                    .x(rect.x)
                    .y(rect.y)
                    .width(rect.width.max(1) as u32)
                    .height(rect.height.max(1) as u32),
            )
            .map_err(|value| error("configure", value))?;
        self.conn.flush().map_err(|value| error("flush", value))
    }

    pub(crate) fn raise(&self, window: Window) -> X11Result<()> {
        self.conn
            .configure_window(window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))
            .map_err(|value| error("stack", value))?;
        self.conn.flush().map_err(|value| error("flush", value))
    }

    pub(crate) fn set_mapped(&self, window: Window, mapped: bool) -> X11Result<()> {
        if mapped {
            self.conn.map_window(window).map_err(|value| error("map", value))?;
        } else {
            self.conn.unmap_window(window).map_err(|value| error("unmap", value))?;
        }
        self.conn.flush().map_err(|value| error("flush", value))
    }

    pub(crate) fn is_viewable(&self, window: Window) -> bool {
        self.conn
            .get_window_attributes(window)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|attributes| attributes.map_state == x11rb::protocol::xproto::MapState::VIEWABLE)
    }
}

/// Converts a GPUI raw window handle value to an XID.
pub(crate) fn window_id(identity: isize) -> X11Result<Window> {
    u32::try_from(identity)
        .ok()
        .filter(|window| *window != 0)
        .ok_or_else(|| "x11-invalid-window".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_window_identities_are_rejected() {
        assert!(window_id(0).is_err());
        assert!(window_id(-1).is_err());
        assert_eq!(window_id(0x1234).unwrap(), 0x1234);
    }
}
