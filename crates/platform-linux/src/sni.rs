//! StatusNotifierItem host (and watcher when none is running).
//!
//! GNOME has no built-in `org.kde.StatusNotifierWatcher`; when the name is
//! free SuperDesktop owns it so tray applications can register. Items are
//! polled once per second and translated into notify-icon ingress
//! (add/modify/delete) for the shared notification host.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use shell_provider_protocol::{IconData, NotificationEventKind, NotifyIconLayoutVersion};
use zbus::zvariant::OwnedValue;

use crate::common::notify_icon_compat::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_STATE, NIF_TIP, NotifyIconCopyInput, NotifyIconIngress,
    NotifyIconIngressQueue, PACKED_V4_SIZE, publish_icon_pixels,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const POLL: Duration = Duration::from_secs(1);
const ICON_EDGE: u32 = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
struct ItemRef {
    bus: String,
    path: String,
    process_id: u32,
    item_is_menu: bool,
}

/// Live items by (window identity, numeric id).
static ITEMS: Mutex<BTreeMap<(isize, u32), ItemRef>> = Mutex::new(BTreeMap::new());

fn call_connection() -> Option<&'static zbus::blocking::Connection> {
    static CONNECTION: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
    CONNECTION.get_or_init(|| zbus::blocking::Connection::session().ok()).as_ref()
}

pub(crate) fn stable_hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)).max(1)
}

/// `:1.42/org/ayatana/NotificationItem/x` or a bus name (default path).
pub(crate) fn split_service(service: &str) -> (String, String) {
    match service.find('/') {
        Some(index) if index > 0 => (service[..index].to_owned(), service[index..].to_owned()),
        _ => (service.to_owned(), "/StatusNotifierItem".to_owned()),
    }
}

fn identities(item: &ItemRef) -> (isize, u32) {
    (stable_hash(&item.bus) as isize, stable_hash(&item.path))
}

pub(crate) fn item_owner(window_identity: isize) -> Option<u32> {
    ITEMS
        .lock()
        .ok()?
        .iter()
        .find(|((window, _), _)| *window == window_identity)
        .map(|(_, item)| item.process_id)
}

pub(crate) fn invoke(window_identity: isize, numeric_id: u32, kind: NotificationEventKind) -> Result<(), &'static str> {
    let item = ITEMS
        .lock()
        .map_err(|_| "notify-icon-registry-poisoned")?
        .get(&(window_identity, numeric_id))
        .cloned()
        .ok_or("notify-icon-retired")?;
    let method = match kind {
        NotificationEventKind::Activate if item.item_is_menu => "ContextMenu",
        NotificationEventKind::Activate => "Activate",
        NotificationEventKind::Context => "ContextMenu",
        NotificationEventKind::Hover | NotificationEventKind::Focus => return Ok(()),
    };
    let (x, y) = crate::x11::connection()
        .and_then(|connection| connection.pointer())
        .map(|(x, y, _)| (x, y))
        .unwrap_or((0, 0));
    let connection = call_connection().ok_or("notify-icon-bus-unavailable")?;
    connection
        .call_method(Some(item.bus.as_str()), item.path.as_str(), Some(ITEM_INTERFACE), method, &(x, y))
        .map(|_| ())
        .map_err(|_| "notify-icon-callback-failed")
}

#[derive(Default)]
struct WatcherState {
    items: Vec<String>,
}

struct Watcher {
    state: Arc<Mutex<WatcherState>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: &str, #[zbus(header)] header: zbus::message::Header<'_>) {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let service = if service.starts_with('/') { format!("{sender}{service}") } else { service.to_owned() };
        if let Ok(mut state) = self.state.lock()
            && !state.items.contains(&service)
        {
            state.items.push(service);
        }
    }

    fn register_status_notifier_host(&self, service: &str) {
        let _ = service;
    }

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.state.lock().map(|state| state.items.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

pub(crate) struct SniHost {
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl SniHost {
    pub(crate) fn start(queue: Arc<Mutex<NotifyIconIngressQueue>>) -> Result<Self, &'static str> {
        let connection = zbus::blocking::Connection::session().map_err(|_| "sni-session-bus-unavailable")?;
        let state = Arc::new(Mutex::new(WatcherState::default()));
        let owns_watcher = connection
            .request_name_with_flags(WATCHER, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .is_ok_and(|reply| matches!(reply, zbus::fdo::RequestNameReply::PrimaryOwner));
        if owns_watcher {
            connection
                .object_server()
                .at("/StatusNotifierWatcher", Watcher { state: Arc::clone(&state) })
                .map_err(|_| "sni-watcher-serve-failed")?;
        } else if let Some(unique) = connection.unique_name().map(ToString::to_string) {
            let _ = connection.call_method(
                Some(WATCHER),
                "/StatusNotifierWatcher",
                Some(WATCHER),
                "RegisterStatusNotifierHost",
                &(unique.as_str(),),
            );
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker = std::thread::Builder::new()
            .name("superdesktop-sni".into())
            .spawn(move || poll_items(&connection, owns_watcher, &state, &queue, &worker_stopped))
            .map_err(|_| "sni-worker-spawn-failed")?;
        Ok(Self {
            stopped,
            worker: Some(worker),
        })
    }

    pub(crate) fn identity(&self) -> isize {
        std::process::id() as isize
    }

    pub(crate) fn stop(mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ItemSnapshot {
    tooltip: String,
    visible: bool,
    pixels: Option<IconData>,
}

fn poll_items(
    connection: &zbus::blocking::Connection,
    owns_watcher: bool,
    state: &Arc<Mutex<WatcherState>>,
    queue: &Arc<Mutex<NotifyIconIngressQueue>>,
    stopped: &AtomicBool,
) {
    let dbus = zbus::blocking::fdo::DBusProxy::new(connection).ok();
    let mut known = HashMap::<String, (ItemRef, ItemSnapshot)>::new();
    while !stopped.load(Ordering::Acquire) {
        let services = if owns_watcher {
            state.lock().map(|state| state.items.clone()).unwrap_or_default()
        } else {
            remote_items(connection)
        };
        let mut alive = Vec::new();
        for service in services {
            let (bus, path) = split_service(&service);
            let has_owner = dbus
                .as_ref()
                .and_then(|dbus| dbus.name_has_owner(bus.as_str().try_into().ok()?).ok())
                .unwrap_or(false);
            if !has_owner {
                continue;
            }
            let Some((item_is_menu, snapshot)) = read_item(connection, &bus, &path) else {
                continue;
            };
            let process_id = dbus
                .as_ref()
                .and_then(|dbus| dbus.get_connection_unix_process_id(bus.as_str().try_into().ok()?).ok())
                .unwrap_or(0)
                .max(1);
            let item = ItemRef { bus, path, process_id, item_is_menu };
            let message = match known.get(&service) {
                None => Some(0),
                Some((_, previous)) if *previous != snapshot => Some(1),
                Some(_) => None,
            };
            if let Ok(mut items) = ITEMS.lock() {
                items.insert(identities(&item), item.clone());
            }
            if let Some(message) = message {
                push(queue, message, &item, &snapshot);
            }
            known.insert(service.clone(), (item, snapshot));
            alive.push(service);
        }
        if owns_watcher && let Ok(mut state) = state.lock() {
            state.items.retain(|service| alive.contains(service));
        }
        let gone = known.keys().filter(|service| !alive.contains(service)).cloned().collect::<Vec<_>>();
        for service in gone {
            if let Some((item, snapshot)) = known.remove(&service) {
                push(queue, 2, &item, &snapshot);
                if let Ok(mut items) = ITEMS.lock() {
                    items.remove(&identities(&item));
                }
                publish_icon_pixels(icon_handle(&item), None);
            }
        }
        std::thread::sleep(POLL);
    }
}

fn remote_items(connection: &zbus::blocking::Connection) -> Vec<String> {
    zbus::blocking::fdo::PropertiesProxy::builder(connection)
        .destination(WATCHER)
        .and_then(|builder| builder.path("/StatusNotifierWatcher"))
        .and_then(|builder| builder.build())
        .ok()
        .and_then(|proxy| proxy.get(WATCHER.try_into().ok()?, "RegisteredStatusNotifierItems").ok())
        .and_then(|value| Vec::<String>::try_from(value).ok())
        .unwrap_or_default()
}

fn icon_handle(item: &ItemRef) -> isize {
    stable_hash(&format!("{}{}", item.bus, item.path)) as isize
}

fn read_item(connection: &zbus::blocking::Connection, bus: &str, path: &str) -> Option<(bool, ItemSnapshot)> {
    let proxy = zbus::blocking::fdo::PropertiesProxy::builder(connection)
        .destination(bus.to_owned())
        .ok()?
        .path(path.to_owned())
        .ok()?
        .build()
        .ok()?;
    let properties = proxy.get_all(ITEM_INTERFACE.try_into().ok()?).ok()?;
    let text = |key: &str| properties.get(key).and_then(|value| String::try_from(value.try_clone().ok()?).ok()).unwrap_or_default();
    let tooltip_title = properties
        .get("ToolTip")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(value).ok())
        .map(|(_, _, title, _)| title)
        .filter(|title| !title.is_empty());
    let tooltip = tooltip_title.unwrap_or_else(|| {
        let title = text("Title");
        if title.is_empty() { text("Id") } else { title }
    });
    let item_is_menu = properties
        .get("ItemIsMenu")
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false);
    let pixels = properties
        .get("IconPixmap")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<(i32, i32, Vec<u8>)>::try_from(value).ok())
        .and_then(|pixmaps| best_pixmap(&pixmaps))
        .or_else(|| {
            let name = text("IconName");
            let theme_path = text("IconThemePath");
            (!name.is_empty())
                .then(|| {
                    let local = (!theme_path.is_empty())
                        .then(|| find_in_theme_path(&theme_path, &name))
                        .flatten();
                    local
                        .and_then(|path| crate::icon_theme::load(&path, ICON_EDGE))
                        .or_else(|| crate::icon_theme::load_named(&[name.as_str()], ICON_EDGE))
                })
                .flatten()
        });
    Some((
        item_is_menu,
        ItemSnapshot {
            tooltip,
            visible: text("Status") != "Passive",
            pixels,
        },
    ))
}

fn find_in_theme_path(root: &str, name: &str) -> Option<std::path::PathBuf> {
    let mut stack = vec![std::path::PathBuf::from(root)];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(&directory).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_stem().is_some_and(|stem| stem == name) {
                return Some(path);
            }
        }
    }
    None
}

/// ARGB32 in network byte order; prefers the largest image not above the
/// icon edge, else the smallest larger one.
fn best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<IconData> {
    let valid = pixmaps.iter().filter(|(width, height, data)| {
        *width > 0 && *height > 0 && data.len() == (*width as usize) * (*height as usize) * 4
    });
    let chosen = valid
        .clone()
        .filter(|(width, _, _)| *width as u32 <= ICON_EDGE)
        .max_by_key(|(width, _, _)| *width)
        .or_else(|| valid.min_by_key(|(width, _, _)| *width))?;
    let (width, height, data) = chosen;
    let rgba = data
        .chunks_exact(4)
        .flat_map(|argb| [argb[1], argb[2], argb[3], argb[0]])
        .collect::<Vec<_>>();
    let image = image::RgbaImage::from_raw(*width as u32, *height as u32, rgba)?;
    let image = if image.width() > ICON_EDGE {
        image::imageops::resize(&image, ICON_EDGE, ICON_EDGE, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    Some(IconData { width: image.width(), height: image.height(), rgba: image.into_raw() })
}

fn push(queue: &Arc<Mutex<NotifyIconIngressQueue>>, message: u32, item: &ItemRef, snapshot: &ItemSnapshot) {
    let handle = icon_handle(item);
    if message != 2 {
        publish_icon_pixels(handle, snapshot.pixels.clone());
    }
    let (window_identity, numeric_id) = identities(item);
    let mut tooltip_utf16 = snapshot.tooltip.encode_utf16().take(127).collect::<Vec<_>>();
    tooltip_utf16.push(0);
    let flags = NIF_MESSAGE | NIF_TIP | NIF_STATE | NIF_SHOWTIP | if snapshot.pixels.is_some() { NIF_ICON } else { 0 };
    let input = NotifyIconCopyInput {
        cb_size: PACKED_V4_SIZE,
        flags,
        process_id: item.process_id,
        // SAFETY: getsid has no preconditions.
        session_id: unsafe { libc::getsid(0) }.max(1) as u32,
        window_identity,
        numeric_id,
        guid: None,
        callback_message: 0x8000,
        requested_version: Some(NotifyIconLayoutVersion::V4),
        tooltip_utf16,
        info_utf16: Vec::new(),
        info_title_utf16: Vec::new(),
        info_flags: 0,
        info_timeout_ms: 0,
        realtime: false,
        visible: snapshot.visible,
        borrowed_hicon: handle,
        captured_pixels: None,
    };
    if let Ok(mut queue) = queue.lock() {
        queue.push(NotifyIconIngress { message, input });
    }
}

#[allow(dead_code)]
fn value_text(value: &OwnedValue) -> Option<String> {
    String::try_from(value.try_clone().ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_split_into_bus_and_path() {
        assert_eq!(split_service(":1.4/org/ayatana/NotificationItem/a"), (":1.4".into(), "/org/ayatana/NotificationItem/a".into()));
        assert_eq!(split_service("org.kde.StatusNotifierItem-12-1"), ("org.kde.StatusNotifierItem-12-1".into(), "/StatusNotifierItem".into()));
    }

    #[test]
    fn pixmaps_convert_from_network_argb() {
        let pixmaps = vec![(1, 1, vec![255, 10, 20, 30]), (64, 64, vec![0; 64 * 64 * 4])];
        let icon = best_pixmap(&pixmaps).unwrap();
        assert_eq!((icon.width, icon.height), (1, 1));
        assert_eq!(icon.rgba, vec![10, 20, 30, 255]);
        let large = best_pixmap(&[(64, 64, vec![255; 64 * 64 * 4])]).unwrap();
        assert_eq!(large.width, ICON_EDGE);
        assert!(best_pixmap(&[(2, 2, vec![0; 3])]).is_none());
    }
}
