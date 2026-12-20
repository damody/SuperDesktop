//! Desktop notifications observed on the session bus.
//!
//! When nobody owns `org.freedesktop.Notifications`, SuperDesktop serves it
//! (minimal server: capabilities `body`, `actions`). When another server owns
//! it (GNOME Shell), a second connection becomes a bus monitor for `Notify`
//! calls, their replies and `NotificationClosed` signals.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use shell_provider_protocol::{
    IconData, IconKey, NotificationSeverity, OwnedNotification, WindowsNotificationChange,
};
use zbus::zvariant::OwnedValue;

const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const MAX_RETAINED: usize = 400;
const MAX_TEXT: usize = 1_024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NotificationMode {
    Server,
    Monitor,
    Unavailable(String),
}

pub(crate) struct NotificationFeed {
    mode: Mutex<NotificationMode>,
    items: Mutex<BTreeMap<u32, OwnedNotification>>,
    dirty: AtomicBool,
    last_change: AtomicU8,
    last_id: AtomicU32,
    next_server_id: AtomicU32,
    generation: AtomicU64,
}

impl NotificationFeed {
    fn new() -> Self {
        Self {
            mode: Mutex::new(NotificationMode::Unavailable("notification bus starting".into())),
            items: Mutex::new(BTreeMap::new()),
            dirty: AtomicBool::new(true),
            last_change: AtomicU8::new(0),
            last_id: AtomicU32::new(0),
            next_server_id: AtomicU32::new(1),
            generation: AtomicU64::new(1),
        }
    }

    pub(crate) fn mode(&self) -> NotificationMode {
        self.mode.lock().map(|mode| mode.clone()).unwrap_or(NotificationMode::Unavailable("poisoned".into()))
    }

    fn set_mode(&self, mode: NotificationMode) {
        if let Ok(mut current) = self.mode.lock() {
            *current = mode;
        }
        self.dirty.store(true, Ordering::Release);
    }

    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn last_id(&self) -> u32 {
        self.last_id.load(Ordering::Acquire)
    }

    pub(crate) fn last_change(&self) -> WindowsNotificationChange {
        match self.last_change.load(Ordering::Acquire) {
            1 => WindowsNotificationChange::Added,
            2 => WindowsNotificationChange::Removed,
            _ => WindowsNotificationChange::None,
        }
    }

    /// Newest first.
    pub(crate) fn notifications(&self) -> Vec<OwnedNotification> {
        self.items
            .lock()
            .map(|items| items.values().rev().cloned().collect())
            .unwrap_or_default()
    }

    pub(crate) fn remove(&self, id: u32) -> Result<(), String> {
        let removed = self
            .items
            .lock()
            .map_err(|_| "notification feed poisoned".to_owned())?
            .remove(&id)
            .is_some();
        if !removed {
            return Err("notification identity is stale".into());
        }
        self.changed(2, id);
        Ok(())
    }

    pub(crate) fn clear(&self) -> Result<(), String> {
        self.items.lock().map_err(|_| "notification feed poisoned".to_owned())?.clear();
        self.changed(2, 0);
        Ok(())
    }

    fn changed(&self, kind: u8, id: u32) {
        self.last_change.store(kind, Ordering::Release);
        self.last_id.store(id, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    fn admit(&self, id: u32, incoming: Incoming) {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel);
        let notification = incoming.into_owned(id, generation);
        if let Ok(mut items) = self.items.lock() {
            items.insert(id, notification);
            while items.len() > MAX_RETAINED {
                let oldest = *items.keys().next().unwrap_or(&id);
                items.remove(&oldest);
            }
        }
        self.changed(1, id);
    }

    fn closed(&self, id: u32) {
        let removed = self.items.lock().ok().and_then(|mut items| items.remove(&id)).is_some();
        if removed {
            self.changed(2, id);
        }
    }
}

/// Parsed `Notify` arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Incoming {
    pub(crate) app_name: String,
    pub(crate) replaces_id: u32,
    pub(crate) app_icon: String,
    pub(crate) summary: String,
    pub(crate) body: String,
    pub(crate) urgency: u8,
    pub(crate) image: Option<IconData>,
}

type NotifyArgs = (String, u32, String, String, String, Vec<String>, HashMap<String, OwnedValue>, i32);

impl Incoming {
    fn from_args(args: NotifyArgs) -> Self {
        let (app_name, replaces_id, app_icon, summary, body, _actions, hints, _timeout) = args;
        let urgency = hints
            .get("urgency")
            .and_then(|value| u8::try_from(value).ok())
            .unwrap_or(1);
        let image = ["image-data", "image_data", "icon_data"]
            .into_iter()
            .find_map(|key| hints.get(key))
            .and_then(image_data);
        Self {
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            urgency,
            image,
        }
    }

    fn into_owned(self, id: u32, generation: u64) -> OwnedNotification {
        let label = if self.app_name.trim().is_empty() { "Notification".to_owned() } else { bounded(&self.app_name) };
        let icon = self.image.or_else(|| {
            (!self.app_icon.is_empty())
                .then(|| crate::icon_theme::load_named(&[self.app_icon.as_str()], 32))
                .flatten()
        });
        OwnedNotification {
            notification_id: format!("windows:{id}"),
            key: IconKey {
                client_id: format!("dbus-notify:{label}"),
                icon_id: stable_hash(&label),
            },
            application_label: label,
            title: bounded(&strip_markup(&self.summary)),
            body: bounded(&strip_markup(&self.body)),
            severity: if self.urgency >= 2 { NotificationSeverity::Warning } else { NotificationSeverity::Information },
            admitted_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |value| value.as_millis() as u64),
            generation,
            icon,
        }
    }
}

/// `(iiibiiay)`: width, height, rowstride, has_alpha, bits, channels, data.
fn image_data(value: &OwnedValue) -> Option<IconData> {
    let (width, height, stride, alpha, _bits, channels, data): (i32, i32, i32, bool, i32, i32, Vec<u8>) =
        value.try_clone().ok()?.try_into().ok()?;
    let (width, height, stride) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?, usize::try_from(stride).ok()?);
    let channels = usize::try_from(channels).ok()?;
    if width == 0 || height == 0 || width > 1024 || height > 1024 || !(channels == 3 || channels == 4) {
        return None;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height as usize {
        let line = data.get(row * stride..row * stride + width as usize * channels)?;
        for pixel in line.chunks_exact(channels) {
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], if alpha && channels == 4 { pixel[3] } else { 255 }]);
        }
    }
    let image = image::RgbaImage::from_raw(width, height, rgba)?;
    let image = if width > 64 || height > 64 {
        image::imageops::resize(&image, 64, 64, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    Some(IconData { width: image.width(), height: image.height(), rgba: image.into_raw() })
}

/// Notification bodies may carry a small HTML subset; keep the text.
pub(crate) fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn bounded(text: &str) -> String {
    let mut end = text.len().min(MAX_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim().to_owned()
}

fn stable_hash(text: &str) -> u32 {
    // FNV-1a; stable across runs unlike `DefaultHasher`.
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)).max(1)
}

/// The process-wide feed; the bus worker starts on first use.
pub(crate) fn shared_feed() -> Result<Arc<NotificationFeed>, String> {
    static FEED: OnceLock<Arc<NotificationFeed>> = OnceLock::new();
    let feed = FEED.get_or_init(|| {
        let feed = Arc::new(NotificationFeed::new());
        let worker = Arc::clone(&feed);
        let _ = std::thread::Builder::new()
            .name("superdesktop-notifications".into())
            .spawn(move || {
                if let Err(error) = run(&worker) {
                    worker.set_mode(NotificationMode::Unavailable(error));
                }
            });
        feed
    });
    Ok(Arc::clone(feed))
}

fn run(feed: &Arc<NotificationFeed>) -> Result<(), String> {
    let connection = zbus::blocking::Connection::session().map_err(|error| format!("session bus: {error}"))?;
    let owned = connection
        .request_name_with_flags(NOTIFICATIONS, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .is_ok_and(|reply| matches!(reply, zbus::fdo::RequestNameReply::PrimaryOwner));
    if owned {
        connection
            .object_server()
            .at("/org/freedesktop/Notifications", Server { feed: Arc::clone(feed) })
            .map_err(|error| format!("notification server: {error}"))?;
        feed.set_mode(NotificationMode::Server);
        // The blocking connection dispatches on its own executor thread.
        loop {
            std::thread::park();
        }
    }
    monitor(feed)
}

struct Server {
    feed: Arc<NotificationFeed>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into(), "actions".into(), "persistence".into()]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let incoming = Incoming::from_args((app_name, replaces_id, app_icon, summary, body, actions, hints, expire_timeout));
        let id = if incoming.replaces_id != 0 {
            incoming.replaces_id
        } else {
            self.feed.next_server_id.fetch_add(1, Ordering::AcqRel).max(1)
        };
        self.feed.admit(id, incoming);
        id
    }

    fn close_notification(&self, id: u32) {
        self.feed.closed(id);
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("SuperDesktop".into(), "SuperDesktop".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }
}

fn monitor(feed: &Arc<NotificationFeed>) -> Result<(), String> {
    let lookup = zbus::blocking::Connection::session().map_err(|error| format!("session bus: {error}"))?;
    let name: zbus::names::BusName<'_> = NOTIFICATIONS.try_into().map_err(|error| format!("bus name: {error}"))?;
    let owner = zbus::blocking::fdo::DBusProxy::new(&lookup)
        .map_err(|error| format!("bus proxy: {error}"))?
        .get_name_owner(name)
        .map_err(|error| format!("notification server owner: {error}"))?
        .to_string();
    let connection = zbus::blocking::Connection::session().map_err(|error| format!("session bus: {error}"))?;
    let rules = [
        format!("type='method_call',interface='{NOTIFICATIONS}',member='Notify'"),
        format!("type='method_return',sender='{owner}'"),
        format!("type='signal',interface='{NOTIFICATIONS}',member='NotificationClosed'"),
    ];
    let rules = rules
        .iter()
        .map(|rule| zbus::MatchRule::try_from(rule.as_str()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("match rule: {error}"))?;
    zbus::blocking::fdo::MonitoringProxy::new(&connection)
        .map_err(|error| format!("monitoring proxy: {error}"))?
        .become_monitor(&rules, 0)
        .map_err(|error| format!("bus monitor refused: {error}"))?;
    feed.set_mode(NotificationMode::Monitor);
    let mut pending = HashMap::<(String, u32), Incoming>::new();
    for message in zbus::blocking::MessageIterator::from(&connection) {
        let Ok(message) = message else {
            continue;
        };
        let header = message.header();
        match header.message_type() {
            zbus::message::Type::MethodCall => {
                let Some(sender) = header.sender().map(ToString::to_string) else {
                    continue;
                };
                if let Ok(args) = message.body().deserialize::<NotifyArgs>() {
                    if pending.len() > 256 {
                        pending.clear();
                    }
                    pending.insert((sender, header.primary().serial_num().get()), Incoming::from_args(args));
                }
            }
            zbus::message::Type::MethodReturn => {
                let (Some(destination), Some(serial)) = (header.destination(), header.reply_serial()) else {
                    continue;
                };
                if let Some(incoming) = pending.remove(&(destination.to_string(), serial.get()))
                    && let Ok(id) = message.body().deserialize::<u32>()
                {
                    feed.admit(id, incoming);
                }
            }
            zbus::message::Type::Signal => {
                if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() {
                    feed.closed(id);
                }
            }
            _ => {}
        }
    }
    Err("bus monitor ended".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_stripped_and_text_bounded() {
        assert_eq!(strip_markup("<b>Hi</b> &amp; <i>bye</i>"), "Hi & bye");
        assert_eq!(bounded(&"é".repeat(1_000)).len() <= MAX_TEXT, true);
    }

    #[test]
    fn feed_tracks_admission_and_close() {
        let feed = NotificationFeed::new();
        feed.admit(7, Incoming { app_name: "Mail".into(), summary: "New".into(), body: "<b>x</b>".into(), urgency: 2, ..Incoming::default() });
        let items = feed.notifications();
        assert_eq!(items[0].notification_id, "windows:7");
        assert_eq!(items[0].body, "x");
        assert_eq!(items[0].severity, NotificationSeverity::Warning);
        assert_eq!(feed.last_change(), WindowsNotificationChange::Added);
        feed.closed(7);
        assert!(feed.notifications().is_empty());
        assert!(feed.remove(7).is_err());
    }
}
