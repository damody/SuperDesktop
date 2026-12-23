//! Linux counterpart of `platform-win::common::notify_icon_compat`.
//!
//! The Windows module copies `NOTIFYICONDATAW` from the tray message window.
//! On Linux the same owned ingress is fed by the StatusNotifierItem host in
//! `crate::sni`: every registered item becomes a notify icon whose
//! `window_identity` names the D-Bus sender and whose `numeric_id` names the
//! object path, and callbacks become `Activate`/`ContextMenu` calls.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use shell_provider_protocol::{
    IconData, NotificationEventKind, NotificationSeverity, NotifyIconCallbackRoute,
    NotifyIconClientIdentity, NotifyIconIdentity, NotifyIconLayoutVersion,
    OwnedNotificationContent, OwnedNotifyIcon, Validate,
};

pub(crate) const NIF_MESSAGE: u32 = 0x01;
pub(crate) const NIF_ICON: u32 = 0x02;
pub(crate) const NIF_TIP: u32 = 0x04;
pub(crate) const NIF_STATE: u32 = 0x08;
const NIF_INFO: u32 = 0x10;
const NIF_GUID: u32 = 0x20;
const NIF_REALTIME: u32 = 0x40;
pub(crate) const NIF_SHOWTIP: u32 = 0x80;
const SUPPORTED_FLAGS: u32 =
    NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_STATE | NIF_INFO | NIF_GUID | NIF_REALTIME | NIF_SHOWTIP;
const ICON_EDGE: u32 = 32;
const PACKED_V1_SIZE: u32 = 152;
const PACKED_V2_SIZE: u32 = 936;
const PACKED_V3_SIZE: u32 = 952;
pub(crate) const PACKED_V4_SIZE: u32 = 956;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_CONTEXTMENU: u32 = 0x007B;
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
pub const MAX_NOTIFY_ICON_INGRESS: usize = 512;

/// Pixels published by tray items, keyed by the `borrowed_hicon` handle the
/// SNI host assigns. Entries are replaced on every icon change.
static ICON_PIXELS: Mutex<BTreeMap<isize, IconData>> = Mutex::new(BTreeMap::new());

pub(crate) fn publish_icon_pixels(handle: isize, icon: Option<IconData>) {
    if let Ok(mut pixels) = ICON_PIXELS.lock() {
        match icon {
            Some(icon) => {
                pixels.insert(handle, icon);
            }
            None => {
                pixels.remove(&handle);
            }
        }
    }
}

fn icon_pixels(handle: isize, edge: u32) -> Option<IconData> {
    let icon = ICON_PIXELS.lock().ok()?.get(&handle).cloned()?;
    if icon.width <= edge && icon.height <= edge {
        return Some(icon);
    }
    let image = image::RgbaImage::from_raw(icon.width, icon.height, icon.rgba)?;
    let scaled = image::imageops::resize(&image, edge, edge, image::imageops::FilterType::Triangle);
    Some(IconData { width: edge, height: edge, rgba: scaled.into_raw() })
}

#[derive(Clone, Debug)]
pub struct NotifyIconIngress {
    pub message: u32,
    pub input: NotifyIconCopyInput,
}

#[derive(Debug, Default)]
pub struct NotifyIconIngressQueue {
    events: VecDeque<NotifyIconIngress>,
    overflowed: bool,
}

impl NotifyIconIngressQueue {
    pub fn push(&mut self, event: NotifyIconIngress) -> bool {
        if event.message == 1
            && let Some(existing) = self.events.iter_mut().rev().find(|existing| {
                existing.message == 1
                    && existing.input.process_id == event.input.process_id
                    && existing.input.window_identity == event.input.window_identity
                    && existing.input.numeric_id == event.input.numeric_id
                    && existing.input.guid == event.input.guid
            })
        {
            *existing = event;
            return true;
        }
        if self.events.len() >= MAX_NOTIFY_ICON_INGRESS {
            self.overflowed = true;
            if event.message >= 2
                && let Some(index) = self
                    .events
                    .iter()
                    .position(|existing| existing.message == 1)
            {
                self.events.remove(index);
            } else {
                return false;
            }
        }
        self.events.push_back(event);
        true
    }

    pub fn pop(&mut self) -> Option<NotifyIconIngress> {
        self.events.pop_front()
    }
    pub fn len(&self) -> usize {
        self.events.len()
    }
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotifyIconLayoutMatrix {
    pub v1_size: u32,
    pub v2_size: u32,
    pub v3_size: u32,
    pub v4_size: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotifyIconCopyInput {
    pub cb_size: u32,
    pub flags: u32,
    pub process_id: u32,
    pub session_id: u32,
    pub window_identity: isize,
    pub numeric_id: u32,
    pub guid: Option<[u8; 16]>,
    pub callback_message: u32,
    pub requested_version: Option<NotifyIconLayoutVersion>,
    pub tooltip_utf16: Vec<u16>,
    pub info_utf16: Vec<u16>,
    pub info_title_utf16: Vec<u16>,
    pub info_flags: u32,
    pub info_timeout_ms: u32,
    pub realtime: bool,
    pub visible: bool,
    pub borrowed_hicon: isize,
    pub captured_pixels: Option<IconData>,
}

/// StatusNotifierItem updates always carry the complete icon state.
pub fn merge_notify_icon(
    _current: &OwnedNotifyIcon,
    update: OwnedNotifyIcon,
    _input: &NotifyIconCopyInput,
) -> OwnedNotifyIcon {
    update
}

pub fn copy_notify_icon(
    input: &NotifyIconCopyInput,
    generation: u64,
    validate_live_window: bool,
) -> Result<OwnedNotifyIcon, &'static str> {
    let layout = NotifyIconLayoutMatrix::current()
        .version_for_size(input.cb_size)
        .ok_or("notify-icon-unsupported-layout")?;
    if input.flags & !SUPPORTED_FLAGS != 0 {
        return Err("notify-icon-unsupported-flags");
    }
    if input.tooltip_utf16.len() > 128 {
        return Err("notify-icon-tooltip-capacity");
    }
    if input.info_utf16.len() > 256 || input.info_title_utf16.len() > 64 {
        return Err("notify-icon-info-capacity");
    }
    if input.tooltip_utf16.contains(&0) && input.tooltip_utf16.last().copied() != Some(0) {
        return Err("notify-icon-tooltip-interior-nul");
    }
    if validate_live_window {
        validate_window_owner(input.window_identity, input.process_id, input.session_id)?;
    }
    let tooltip_length = input
        .tooltip_utf16
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(input.tooltip_utf16.len());
    let tooltip = String::from_utf16(&input.tooltip_utf16[..tooltip_length])
        .map_err(|_| "notify-icon-tooltip-utf16")?;
    let decode_info = |units: &[u16]| -> Result<String, &'static str> {
        let length = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        String::from_utf16(&units[..length]).map_err(|_| "notify-icon-info-utf16")
    };
    let notification = if input.flags & NIF_INFO != 0 {
        let body = decode_info(&input.info_utf16)?;
        let title = decode_info(&input.info_title_utf16)?;
        (!title.is_empty() || !body.is_empty()).then_some(OwnedNotificationContent {
            title,
            body,
            severity: match input.info_flags & 0xf {
                2 => NotificationSeverity::Warning,
                3 => NotificationSeverity::Error,
                4 => NotificationSeverity::User,
                _ => NotificationSeverity::Information,
            },
            realtime: input.realtime,
            timeout_ms: input.info_timeout_ms,
        })
    } else {
        None
    };
    let pixels = if input.flags & NIF_ICON != 0 {
        Some(
            icon_pixels(input.borrowed_hicon, ICON_EDGE)
                .ok_or("notify-icon-copy-failed")?,
        )
    } else {
        None
    };
    let icon = OwnedNotifyIcon {
        client: NotifyIconClientIdentity {
            process_id: input.process_id,
            session_id: input.session_id,
            window_identity: input.window_identity as i64,
        },
        identity: NotifyIconIdentity {
            numeric_id: input.numeric_id,
            guid: (input.flags & NIF_GUID != 0)
                .then_some(input.guid)
                .flatten(),
        },
        callback: NotifyIconCallbackRoute {
            message_id: input.callback_message,
            negotiated_version: input.requested_version.unwrap_or(layout),
        },
        tooltip,
        visible: input.visible,
        pixels,
        notification,
        generation,
    };
    icon.validate().map_err(|_| "notify-icon-owned-invalid")?;
    Ok(icon)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotifyIconCallbackPayload {
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
}

pub fn callback_payload(
    icon: &OwnedNotifyIcon,
    kind: NotificationEventKind,
) -> NotifyIconCallbackPayload {
    callback_payload_at(icon, kind, 0, 0)
}

pub fn callback_payload_at(
    icon: &OwnedNotifyIcon,
    kind: NotificationEventKind,
    cursor_x: i32,
    cursor_y: i32,
) -> NotifyIconCallbackPayload {
    let event = match (icon.callback.negotiated_version, kind) {
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Activate) => NIN_SELECT,
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Focus) => NIN_KEYSELECT,
        (_, NotificationEventKind::Activate) => WM_LBUTTONUP,
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Context) => WM_CONTEXTMENU,
        (_, NotificationEventKind::Context) => WM_RBUTTONUP,
        (_, NotificationEventKind::Hover) => WM_MOUSEMOVE,
        (_, NotificationEventKind::Focus) => NIN_KEYSELECT,
    };
    let numeric_id = icon.identity.numeric_id;
    if icon.callback.negotiated_version == NotifyIconLayoutVersion::V4 {
        NotifyIconCallbackPayload {
            message: icon.callback.message_id,
            wparam: usize::from(cursor_x as u16) | (usize::from(cursor_y as u16) << 16),
            lparam: isize::try_from((event & 0xffff) | (numeric_id << 16)).unwrap_or_default(),
        }
    } else {
        NotifyIconCallbackPayload {
            message: icon.callback.message_id,
            wparam: numeric_id as usize,
            lparam: event as isize,
        }
    }
}

impl NotifyIconLayoutMatrix {
    /// Linux ingress always uses the packed V4 layout size.
    pub fn current() -> Self {
        Self {
            v1_size: PACKED_V1_SIZE,
            v2_size: PACKED_V2_SIZE,
            v3_size: PACKED_V3_SIZE,
            v4_size: PACKED_V4_SIZE,
        }
    }

    pub fn version_for_size(self, size: u32) -> Option<NotifyIconLayoutVersion> {
        match size {
            value if value == self.v1_size => Some(NotifyIconLayoutVersion::V1),
            value if value == self.v2_size => Some(NotifyIconLayoutVersion::V2),
            value if value == self.v3_size => Some(NotifyIconLayoutVersion::V3),
            value if value == self.v4_size => Some(NotifyIconLayoutVersion::V4),
            _ => None,
        }
    }
}

/// The StatusNotifierItem host standing in for the tray message window.
pub struct NotifyIconCompatibilityWindow {
    host: Option<crate::sni::SniHost>,
}

impl NotifyIconCompatibilityWindow {
    pub fn start() -> Result<(Self, Arc<Mutex<NotifyIconIngressQueue>>), &'static str> {
        let queue = Arc::new(Mutex::new(NotifyIconIngressQueue::default()));
        let host = crate::sni::SniHost::start(Arc::clone(&queue))?;
        Ok((Self { host: Some(host) }, queue))
    }

    pub fn hwnd_identity(&self) -> isize {
        self.host.as_ref().map_or(0, crate::sni::SniHost::identity)
    }

    pub fn teardown(&mut self) {
        if let Some(host) = self.host.take() {
            host.stop();
        }
    }
}

impl Drop for NotifyIconCompatibilityWindow {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Checks that the item's D-Bus sender is still registered for that process.
pub fn validate_window_owner(
    window_identity: isize,
    expected_process_id: u32,
    expected_session_id: u32,
) -> Result<(), &'static str> {
    let _ = expected_session_id;
    crate::sni::item_owner(window_identity)
        .filter(|process_id| *process_id == expected_process_id)
        .map(|_| ())
        .ok_or("notify-icon-owner-retired")
}

/// Activate → `Activate(x, y)`, Context → `ContextMenu(x, y)`, Hover and
/// Focus are not forwarded (SNI has no equivalent).
pub fn deliver_callback(
    icon: &OwnedNotifyIcon,
    kind: NotificationEventKind,
) -> Result<(), &'static str> {
    crate::sni::invoke(icon.client.window_identity as isize, icon.identity.numeric_id, kind)
}

/// SNI items re-register on their own when a watcher appears.
pub fn request_icon_registration(_process_id: u32) {}

pub fn broadcast_taskbar_created() -> Result<u32, &'static str> {
    Ok(0)
}

pub fn taskbar_created_message() -> Result<u32, &'static str> {
    Ok(0)
}

/// (process, session, window) of the current user session.
/// A console process has no tray-owning window on Linux; tray items arrive
/// through StatusNotifierItem registrations instead.
pub fn current_console_owner() -> Option<(u32, u32, isize)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(message_flags: u32) -> NotifyIconCopyInput {
        NotifyIconCopyInput {
            cb_size: PACKED_V4_SIZE,
            flags: message_flags,
            process_id: 7,
            session_id: 1,
            window_identity: 99,
            numeric_id: 3,
            guid: None,
            callback_message: 0x8000,
            requested_version: Some(NotifyIconLayoutVersion::V4),
            tooltip_utf16: "Tray tip".encode_utf16().collect(),
            info_utf16: Vec::new(),
            info_title_utf16: Vec::new(),
            info_flags: 0,
            info_timeout_ms: 0,
            realtime: false,
            visible: true,
            borrowed_hicon: 42,
            captured_pixels: None,
        }
    }

    #[test]
    fn copies_tooltip_and_published_pixels() {
        publish_icon_pixels(42, Some(IconData { width: 64, height: 64, rgba: vec![255; 64 * 64 * 4] }));
        let icon = copy_notify_icon(&input(NIF_TIP | NIF_ICON), 1, false).unwrap();
        assert_eq!(icon.tooltip, "Tray tip");
        let pixels = icon.pixels.unwrap();
        assert_eq!((pixels.width, pixels.height), (ICON_EDGE, ICON_EDGE));
        publish_icon_pixels(42, None);
        assert!(copy_notify_icon(&input(NIF_TIP | NIF_ICON), 1, false).is_err());
    }

    #[test]
    fn queue_coalesces_modifications() {
        let mut queue = NotifyIconIngressQueue::default();
        assert!(queue.push(NotifyIconIngress { message: 1, input: input(NIF_TIP) }));
        assert!(queue.push(NotifyIconIngress { message: 1, input: input(NIF_TIP) }));
        assert_eq!(queue.len(), 1);
    }
}
