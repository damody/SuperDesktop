//! Linux counterpart of `platform-win::common::taskbar`: task-window
//! snapshots and window effects over EWMH (X11 and XWayland clients), plus
//! placement of the owned dock and popup windows.
//!
//! Window identities have the Windows shape `win:<pid>:<xid hex>` so shared
//! consumers can parse them unchanged.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use settings_store::TaskbarEdge;

use super::appbar_shell_hook::{
    HSHELL_FLASH, HSHELL_WINDOWACTIVATED, HSHELL_WINDOWDESTROYED, OwnedShellHookEvent,
    enqueue_shell_hook_event, strut_for,
};
use super::start_search::desktop_entry;
use crate::{gnome_windows, util, x11};

/// Polling interval of the inventory; X11 property changes are cheap to read.
const INVENTORY_POLL: Duration = Duration::from_millis(250);

static DISPLAY_EVENTS: Mutex<TaskbarDisplayEvents> = Mutex::new(TaskbarDisplayEvents {
    geometry_changed: false,
    resumed: false,
    clock_changed: false,
});

static DOCK_EDGES: Mutex<BTreeMap<isize, TaskbarEdge>> = Mutex::new(BTreeMap::new());

thread_local! {
    static TASKBAR_REFRESH_WAKE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedTaskWindow {
    pub hwnd_identity: isize,
    pub process_id: u32,
    pub window_identity: String,
    pub application_identity: String,
    pub title: String,
    pub visible: bool,
    pub tool_window: bool,
    pub cloaked: bool,
    pub owned_transient: bool,
    pub minimized: bool,
    pub foreground: bool,
}

impl OwnedTaskWindow {
    pub fn is_switchable(&self) -> bool {
        !self.tool_window
            && !self.cloaked
            && !self.owned_transient
            && (self.visible || self.minimized)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MinimizedShelfOutcome {
    Shelved,
    AlreadyShelved,
    NoLongerEligible,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MinimizedShelfReport {
    pub newly_shelved: Vec<String>,
    pub failures: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct MinimizedWindowShelf {
    episodes: BTreeMap<String, MinimizedShelfEpisode>,
    restoring: BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum MinimizedShelfEpisode {
    Shelved(OwnedTaskWindow),
    Failed,
}

fn minimized_shelf_eligible(window: &OwnedTaskWindow) -> bool {
    window.visible
        && window.minimized
        && !window.tool_window
        && !window.cloaked
        && !window.owned_transient
}

impl MinimizedWindowShelf {
    pub fn reconcile(&mut self, windows: &[OwnedTaskWindow]) -> MinimizedShelfReport {
        self.reconcile_with(windows, |window| {
            shelve_minimized_window_to_owned_identity(
                window.hwnd_identity,
                window.process_id,
                &window.window_identity,
            )
        })
    }

    fn reconcile_with(
        &mut self,
        windows: &[OwnedTaskWindow],
        mut shelve: impl FnMut(&OwnedTaskWindow) -> Result<MinimizedShelfOutcome, String>,
    ) -> MinimizedShelfReport {
        self.restoring.retain(|window_identity| {
            windows
                .iter()
                .find(|window| window.window_identity == *window_identity)
                .is_some_and(|window| window.minimized || !window.visible)
        });
        self.episodes.retain(|window_identity, episode| {
            windows
                .iter()
                .find(|window| window.window_identity == *window_identity)
                .is_some_and(|window| match episode {
                    MinimizedShelfEpisode::Shelved(_) => window.minimized && window.visible,
                    MinimizedShelfEpisode::Failed => minimized_shelf_eligible(window),
                })
        });
        let mut report = MinimizedShelfReport::default();
        for window in windows
            .iter()
            .filter(|window| minimized_shelf_eligible(window))
        {
            if self.restoring.contains(&window.window_identity) {
                continue;
            }
            if self.episodes.contains_key(&window.window_identity) {
                continue;
            }
            match shelve(window) {
                Ok(MinimizedShelfOutcome::Shelved | MinimizedShelfOutcome::AlreadyShelved) => {
                    self.episodes.insert(
                        window.window_identity.clone(),
                        MinimizedShelfEpisode::Shelved(window.clone()),
                    );
                    report.newly_shelved.push(window.window_identity.clone());
                }
                Ok(MinimizedShelfOutcome::NoLongerEligible) => {}
                Err(error) => {
                    self.episodes.insert(
                        window.window_identity.clone(),
                        MinimizedShelfEpisode::Failed,
                    );
                    report
                        .failures
                        .push((window.window_identity.clone(), error));
                }
            }
        }
        report
    }

    pub fn begin_restore(&mut self, window_identity: &str) {
        self.episodes.remove(window_identity);
        self.restoring.insert(window_identity.to_owned());
    }

    pub fn task_windows(&self, windows: Vec<OwnedTaskWindow>) -> Vec<OwnedTaskWindow> {
        let mut task_windows = windows
            .into_iter()
            .map(|window| (window.window_identity.clone(), window))
            .collect::<BTreeMap<_, _>>();
        for (window_identity, episode) in &self.episodes {
            let MinimizedShelfEpisode::Shelved(cached) = episode else {
                continue;
            };
            if task_windows
                .get(window_identity)
                .is_some_and(|window| window.minimized)
            {
                let mut task = cached.clone();
                task.visible = true;
                task.minimized = true;
                task.foreground = false;
                task_windows.insert(window_identity.clone(), task);
            }
        }
        task_windows.into_values().collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowAction {
    Activate,
    Minimize,
    Maximize,
    Restore,
    RestoreAndActivate,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskPrimaryOutcome {
    Minimized,
    Activated,
    RestoredAndActivated,
}

impl TaskPrimaryOutcome {
    fn for_window(foreground: bool, minimized: bool) -> Self {
        if minimized {
            Self::RestoredAndActivated
        } else if foreground {
            Self::Minimized
        } else {
            Self::Activated
        }
    }
}

pub fn apply_switchable_window_action(
    window_identity: &str,
    action: WindowAction,
) -> Result<(), String> {
    let window = switchable_task_window(window_identity)?;
    apply_window_action(window.hwnd_identity, action)
}

pub fn activate_taskbar_window(window_identity: &str) -> Result<TaskPrimaryOutcome, String> {
    let window = switchable_task_window(window_identity)?;
    // Taskbar presentation may lag behind foreground and minimize events.
    let outcome = TaskPrimaryOutcome::for_window(window.foreground, window.minimized);
    let action = match outcome {
        TaskPrimaryOutcome::Minimized => WindowAction::Minimize,
        TaskPrimaryOutcome::Activated | TaskPrimaryOutcome::RestoredAndActivated => {
            WindowAction::RestoreAndActivate
        }
    };
    apply_window_action(window.hwnd_identity, action)?;
    Ok(outcome)
}

pub fn move_owned_taskbar_client(
    hwnd_identity: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<bool, String> {
    if hwnd_identity == 0 || width <= 0 || height <= 0 {
        return Err("taskbar-endpoint-invalid".into());
    }
    if owned_window_client_rect(hwnd_identity)? == (left, top, width, height) {
        return Ok(false);
    }
    configure_and_show_taskbar_window(hwnd_identity, left, top, width, height)?;
    Ok(true)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TaskbarDisplayEvents {
    pub geometry_changed: bool,
    pub resumed: bool,
    pub clock_changed: bool,
}

pub fn take_owned_taskbar_display_events() -> TaskbarDisplayEvents {
    DISPLAY_EVENTS
        .lock()
        .map(|mut events| std::mem::take(&mut *events))
        .unwrap_or_default()
}

fn mark_display_event(update: impl FnOnce(&mut TaskbarDisplayEvents)) {
    if let Ok(mut events) = DISPLAY_EVENTS.lock() {
        update(&mut events);
    }
}

/// Per-application volumes: pavucontrol when installed, else GNOME Sound.
pub fn open_volume_mixer() -> Result<(), String> {
    for program in ["pavucontrol", "pwvucontrol"] {
        if util::which(program).is_some() {
            return util::spawn_detached(program, std::iter::empty::<&str>())
                .map_err(|error| format!("volume mixer launch failed: {error}"));
        }
    }
    open_sound_settings()
}

pub fn open_sound_settings() -> Result<(), String> {
    super::desktop::launch_settings_uri("gnome-control-center:sound")
        .map_err(|error| format!("sound settings launch failed: {error:?}"))
}

/// There is no interactive move/size loop for the dock on Linux.
pub fn owned_taskbar_resize_active() -> bool {
    false
}

/// Auto-hide reveal is driven by the shared controller moving the dock;
/// nothing extra has to be posted.
pub fn post_owned_taskbar_reveal(
    hwnd_identity: isize,
    client_left: i32,
    client_top: i32,
    client_height: i32,
    edge: TaskbarEdge,
) -> Result<(), String> {
    let _ = (client_left, client_top, client_height, edge);
    x11::window_id(hwnd_identity).map(|_| ())
}

pub fn set_owned_taskbar_auto_hide_clip(
    hwnd_identity: isize,
    hidden: bool,
) -> Result<bool, String> {
    set_owned_taskbar_edge_clip(hwnd_identity, hidden, TaskbarEdge::Bottom)
}

/// While auto-hidden the dock gives its work area back to applications by
/// dropping the strut; it is restored when revealed.
pub fn set_owned_taskbar_edge_clip(
    hwnd_identity: isize,
    hidden: bool,
    edge: TaskbarEdge,
) -> Result<bool, String> {
    let window = x11::window_id(hwnd_identity)?;
    let connection = x11::connection()?;
    let rect = connection.geometry(window)?;
    let thickness = if hidden { 0 } else { rect.height };
    connection.set_struts(window, rect, strut_for(edge), thickness, screen_rect(connection))?;
    Ok(true)
}

/// First available system monitor of the common desktops.
pub fn task_manager_path() -> Result<PathBuf, &'static str> {
    [
        "gnome-system-monitor",
        "plasma-systemmonitor",
        "ksysguard",
        "xfce4-taskmanager",
        "mate-system-monitor",
    ]
    .into_iter()
    .find_map(util::which)
    .ok_or("task-manager-unavailable")
}

pub fn launch_task_manager() -> Result<u32, &'static str> {
    let path = task_manager_path()?;
    let mut child = util::gui_command(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "task-manager-spawn")?;
    let id = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(id)
}

pub fn set_owned_taskbar_resizable(hwnd_identity: isize, resizable: bool) -> Result<bool, String> {
    set_owned_taskbar_dock(hwnd_identity, resizable, TaskbarEdge::Bottom)
}

/// Records the edge the dock window reserves; the next placement applies it.
pub fn set_owned_taskbar_dock(
    hwnd_identity: isize,
    resizable: bool,
    edge: TaskbarEdge,
) -> Result<bool, String> {
    let _ = resizable;
    x11::window_id(hwnd_identity)?;
    let previous = DOCK_EDGES
        .lock()
        .map_err(|_| "dock-edges-poisoned".to_owned())?
        .insert(hwnd_identity, edge);
    Ok(previous != Some(edge))
}

pub fn physical_cursor_position() -> Result<(i32, i32), String> {
    let (x, y, _) = x11::connection()?.pointer()?;
    Ok((x, y))
}

pub fn owned_window_client_rect(hwnd_identity: isize) -> Result<(i32, i32, i32, i32), String> {
    let rect = x11::connection()?.geometry(x11::window_id(hwnd_identity)?)?;
    Ok((rect.x, rect.y, rect.width, rect.height))
}

/// Leaves minimized windows where the window manager keeps them.
pub fn shelve_minimized_window_to_owned_identity(
    hwnd_identity: isize,
    process_id: u32,
    window_identity: &str,
) -> Result<MinimizedShelfOutcome, String> {
    let Some(observed) = snapshot_one(hwnd_identity) else {
        return Ok(MinimizedShelfOutcome::NoLongerEligible);
    };
    if observed.process_id != process_id
        || observed.window_identity != window_identity
        || !minimized_shelf_eligible(&observed)
    {
        return Ok(MinimizedShelfOutcome::NoLongerEligible);
    }
    Ok(MinimizedShelfOutcome::AlreadyShelved)
}

pub fn snapshot_task_windows() -> Result<Vec<OwnedTaskWindow>, String> {
    let mut windows = enumerate_task_windows()?;
    windows.sort_by(|a, b| a.window_identity.cmp(&b.window_identity));
    Ok(windows)
}

/// Keeps the window manager's client-list order for window switching. Wayland
/// windows, known only through the GNOME Shell extension, follow.
pub fn enumerate_task_windows() -> Result<Vec<OwnedTaskWindow>, String> {
    let connection = x11::connection()?;
    let context = SnapshotContext::new(connection);
    let mut windows = connection
        .client_list()
        .into_iter()
        .filter_map(|window| context.snapshot(window))
        .collect::<Vec<_>>();
    if let Some(wayland) = gnome_windows::windows() {
        windows.extend(
            wayland
                .iter()
                .filter(|window| window.x11_window == 0)
                .map(|window| gnome_task_window(window, context.current_desktop)),
        );
    }
    Ok(windows)
}

fn gnome_task_window(window: &gnome_windows::GnomeWindow, current_desktop: Option<u32>) -> OwnedTaskWindow {
    let identity = window.identity();
    let application_identity = (!window.app_id.is_empty())
        .then(|| desktop_entry::find_entry(&window.app_id))
        .flatten()
        .map(|entry| entry.path.to_string_lossy().into_owned())
        .or_else(|| launched_desktop_file(window.pid).map(|path| path.to_string_lossy().into_owned()))
        .unwrap_or_else(|| format!("wayland-app:{}", if window.app_id.is_empty() { &window.wm_class } else { &window.app_id }));
    OwnedTaskWindow {
        hwnd_identity: identity,
        process_id: window.pid,
        window_identity: format!("win:{}:{identity:x}", window.pid),
        application_identity,
        title: window.title.clone(),
        visible: true,
        tool_window: window.skip_taskbar,
        cloaked: match (u32::try_from(window.workspace).ok(), current_desktop) {
            (Some(workspace), Some(current)) => workspace != current,
            _ => false,
        },
        owned_transient: false,
        minimized: window.minimized,
        foreground: window.focused,
    }
}

/// A Wayland window's frame in screen coordinates.
fn gnome_frame(window: &gnome_windows::GnomeWindow) -> x11::Rect {
    let (x, y, width, height) = window.frame;
    x11::Rect { x, y, width, height }
}

struct SnapshotContext<'a> {
    connection: &'a x11::X11,
    active: Option<u32>,
    current_desktop: Option<u32>,
}

impl<'a> SnapshotContext<'a> {
    fn new(connection: &'a x11::X11) -> Self {
        Self {
            connection,
            active: connection.active_window(),
            current_desktop: connection.current_desktop(),
        }
    }

    fn snapshot(&self, window: u32) -> Option<OwnedTaskWindow> {
        let connection = self.connection;
        // A window that vanished between listing and reading has no geometry.
        connection.geometry(window).ok()?;
        let process_id = connection.pid(window).unwrap_or(0);
        let types = connection.window_types(window);
        let normal_types = ["_NET_WM_WINDOW_TYPE_NORMAL", "_NET_WM_WINDOW_TYPE_DIALOG"]
            .into_iter()
            .filter_map(|name| connection.atom(name).ok())
            .collect::<Vec<_>>();
        let ordinary_type = types.is_empty() || types.iter().any(|kind| normal_types.contains(kind));
        let skip_taskbar = connection.has_state(window, "_NET_WM_STATE_SKIP_TASKBAR");
        let desktop = connection.desktop_of(window);
        let cloaked = match (desktop, self.current_desktop) {
            (Some(desktop), Some(current)) => desktop != u32::MAX && desktop != current,
            _ => false,
        };
        let (instance, class) = connection.class(window);
        Some(OwnedTaskWindow {
            hwnd_identity: window as isize,
            process_id,
            window_identity: format!("win:{process_id}:{window:x}"),
            application_identity: application_identity(process_id, &instance, &class),
            title: connection.title(window),
            visible: true,
            tool_window: skip_taskbar || !ordinary_type,
            cloaked,
            owned_transient: connection.transient_for(window).is_some(),
            minimized: connection.minimized(window),
            foreground: self.active == Some(window),
        })
    }
}

fn snapshot_one(identity: isize) -> Option<OwnedTaskWindow> {
    let connection = x11::connection().ok()?;
    if let Some(id) = gnome_windows::extension_window_id(identity) {
        let current_desktop = connection.current_desktop();
        return gnome_windows::window(id)
            .filter(|window| window.x11_window == 0)
            .map(|window| gnome_task_window(&window, current_desktop));
    }
    let window = x11::window_id(identity).ok()?;
    if !connection.client_list().contains(&window) {
        return None;
    }
    SnapshotContext::new(connection).snapshot(window)
}

/// Application identity shared with pinning: the matching desktop entry
/// path, else the process executable, else the window class.
fn application_identity(process_id: u32, instance: &str, class: &str) -> String {
    static CACHE: Mutex<Option<HashMap<(u32, String), String>>> = Mutex::new(None);
    let key = (process_id, class.to_owned());
    if let Ok(cache) = CACHE.lock()
        && let Some(found) = cache.as_ref().and_then(|cache| cache.get(&key))
    {
        return found.clone();
    }
    let resolved = launched_desktop_file(process_id)
        .or_else(|| desktop_entry::entry_for_window_class(class).map(|entry| entry.path))
        .or_else(|| desktop_entry::entry_for_window_class(instance).map(|entry| entry.path))
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| {
            (process_id != 0)
                .then(|| std::fs::read_link(format!("/proc/{process_id}/exe")).ok())
                .flatten()
                .and_then(|path| desktop_entry::entry_for_executable(&path).map(|entry| entry.path).or(Some(path)))
                .map(|path| path.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| format!("x11-class:{class}"));
    if let Ok(mut cache) = CACHE.lock() {
        let cache = cache.get_or_insert_with(HashMap::new);
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(key, resolved.clone());
    }
    resolved
}

/// The desktop entry a process was launched from, as GIO and SuperDesktop's
/// own launcher record it in `GIO_LAUNCHED_DESKTOP_FILE`. The record is
/// inherited by every descendant, so it only counts for the launched process:
/// GIO stores that process's id, SuperDesktop its own (the parent's).
fn launched_desktop_file(process_id: u32) -> Option<std::path::PathBuf> {
    if process_id == 0 {
        return None;
    }
    let environ = std::fs::read(format!("/proc/{process_id}/environ")).ok()?;
    let variable = |name: &str| {
        environ.split(|byte| *byte == 0).find_map(|entry| {
            entry
                .strip_prefix(name.as_bytes())
                .and_then(|rest| rest.strip_prefix(b"="))
                .map(|value| String::from_utf8_lossy(value).into_owned())
        })
    };
    let path = std::path::PathBuf::from(variable("GIO_LAUNCHED_DESKTOP_FILE")?);
    let launcher = variable("GIO_LAUNCHED_DESKTOP_FILE_PID")?.parse::<u32>().ok()?;
    let parent = std::fs::read_to_string(format!("/proc/{process_id}/stat")).ok().and_then(|stat| {
        // The command name may contain spaces; fields resume after its ')'.
        stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse::<u32>().ok()
    });
    ((launcher == process_id || Some(launcher) == parent) && path.is_file()).then_some(path)
}

pub fn task_window_monitor_name(hwnd_identity: isize) -> Option<String> {
    let connection = x11::connection().ok()?;
    let rect = match gnome_windows::extension_window_id(hwnd_identity) {
        Some(id) => gnome_frame(&gnome_windows::window(id)?),
        None => connection.geometry(x11::window_id(hwnd_identity).ok()?).ok()?,
    };
    monitor_for_rect(&connection.monitors().ok()?, rect).map(|monitor| monitor.name.clone())
}

fn monitor_for_rect(monitors: &[x11::MonitorInfo], rect: x11::Rect) -> Option<&x11::MonitorInfo> {
    let center = (rect.x + rect.width / 2, rect.y + rect.height / 2);
    monitors
        .iter()
        .find(|monitor| {
            let bounds = monitor.bounds;
            center.0 >= bounds.x
                && center.0 < bounds.x + bounds.width
                && center.1 >= bounds.y
                && center.1 < bounds.y + bounds.height
        })
        .or_else(|| monitors.iter().find(|monitor| monitor.primary))
        .or_else(|| monitors.first())
}

/// Whole X screen rectangle (struts are relative to it).
pub(crate) fn screen_rect(connection: &x11::X11) -> x11::Rect {
    connection
        .geometry(connection.root)
        .unwrap_or(x11::Rect { x: 0, y: 0, width: 0, height: 0 })
}

/// Wakes the taskbar's owner on the GPUI thread.
pub fn request_taskbar_refresh() {
    let _ = TASKBAR_REFRESH_WAKE.try_with(|wake| {
        if let Some(wake) = wake.borrow().as_ref() {
            wake();
        }
    });
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FullscreenMonitor(isize);

/// Polls the window manager's client list on the owning GPUI thread and
/// synthesizes Shell Hook events for activation, destruction and urgency.
pub struct TaskWindowInventory {
    owns_wake: bool,
    windows: BTreeMap<isize, OwnedTaskWindow>,
    urgent: BTreeSet<isize>,
    active: Option<isize>,
    monitor_names: BTreeMap<isize, String>,
    monitors: Vec<x11::MonitorInfo>,
    track_monitors: bool,
    reconcile_at: Instant,
    last_wall_clock: Option<std::time::SystemTime>,
    fullscreen_monitor: Option<FullscreenMonitor>,
}

impl TaskWindowInventory {
    pub fn set_monitor_tracking(&mut self, enabled: bool, now: Instant) {
        if self.track_monitors == enabled {
            return;
        }
        self.track_monitors = enabled;
        self.invalidate(now);
    }

    pub fn monitor_name(&self, hwnd_identity: isize) -> Option<&str> {
        self.monitor_names.get(&hwnd_identity).map(String::as_str)
    }

    pub fn invalidate(&mut self, now: Instant) {
        self.reconcile_at = now;
    }

    pub fn next_refresh_deadline(&self) -> Instant {
        self.reconcile_at
    }

    pub fn subscribe() -> Self {
        Self::subscribe_inner(None)
    }

    /// Wakes the owner when `request_taskbar_refresh` is called.
    pub fn subscribe_with_wake(wake: impl Fn() + 'static) -> Self {
        Self::subscribe_inner(Some(Box::new(wake)))
    }

    fn subscribe_inner(wake: Option<Box<dyn Fn()>>) -> Self {
        let owns_wake = wake.is_some();
        if let Some(wake) = wake {
            TASKBAR_REFRESH_WAKE.with(|slot| *slot.borrow_mut() = Some(wake));
        }
        Self {
            owns_wake,
            windows: BTreeMap::new(),
            urgent: BTreeSet::new(),
            active: None,
            monitor_names: BTreeMap::new(),
            monitors: Vec::new(),
            track_monitors: false,
            reconcile_at: Instant::now(),
            last_wall_clock: None,
            fullscreen_monitor: None,
        }
    }

    /// Rescans when due. Returns whether the visible task set changed.
    pub fn refresh(&mut self, now: Instant) -> Result<bool, String> {
        if now < self.reconcile_at {
            return Ok(false);
        }
        self.reconcile_at = now + INVENTORY_POLL;
        self.observe_clock();
        if super::appearance::poll_system_appearance_signal() {
            request_taskbar_refresh();
        }
        let connection = x11::connection()?;
        let monitors = connection.monitors().unwrap_or_default();
        if monitors != self.monitors {
            if !self.monitors.is_empty() {
                mark_display_event(|events| events.geometry_changed = true);
            }
            self.monitors = monitors;
        }
        let windows = enumerate_task_windows()?
            .into_iter()
            .map(|window| (window.hwnd_identity, window))
            .collect::<BTreeMap<_, _>>();
        let active = windows.values().find(|window| window.foreground).map(|window| window.hwnd_identity);
        for (identity, window) in &self.windows {
            if !windows.contains_key(identity) {
                enqueue_shell_hook_event(hook_event(HSHELL_WINDOWDESTROYED, window));
            }
        }
        if active != self.active
            && let Some(window) = active.and_then(|identity| windows.get(&identity))
        {
            enqueue_shell_hook_event(hook_event(HSHELL_WINDOWACTIVATED, window));
        }
        let wayland = windows
            .keys()
            .any(|identity| gnome_windows::extension_window_id(*identity).is_some())
            .then(gnome_windows::windows)
            .flatten()
            .unwrap_or_default()
            .into_iter()
            .map(|window| (window.identity(), window))
            .collect::<BTreeMap<_, _>>();
        let has_state = |identity: isize, state: &'static str| match wayland.get(&identity) {
            Some(window) => match state {
                "_NET_WM_STATE_DEMANDS_ATTENTION" => window.demands_attention,
                _ => window.fullscreen,
            },
            None => x11::window_id(identity).is_ok_and(|window| connection.has_state(window, state)),
        };
        let geometry = |identity: isize| match wayland.get(&identity) {
            Some(window) => Some(gnome_frame(window)),
            None => connection.geometry(x11::window_id(identity).ok()?).ok(),
        };
        let urgent = windows
            .keys()
            .copied()
            .filter(|identity| has_state(*identity, "_NET_WM_STATE_DEMANDS_ATTENTION"))
            .collect::<BTreeSet<_>>();
        for identity in urgent.difference(&self.urgent) {
            if let Some(window) = windows.get(identity) {
                enqueue_shell_hook_event(hook_event(HSHELL_FLASH, window));
            }
        }
        if self.track_monitors {
            self.monitor_names = windows
                .keys()
                .filter_map(|identity| {
                    let rect = geometry(*identity)?;
                    Some((*identity, monitor_for_rect(&self.monitors, rect)?.name.clone()))
                })
                .collect();
        } else {
            self.monitor_names.clear();
        }
        self.fullscreen_monitor = active
            .filter(|identity| has_state(*identity, "_NET_WM_STATE_FULLSCREEN"))
            .and_then(geometry)
            .and_then(|rect| {
                let monitor = monitor_for_rect(&self.monitors, rect)?;
                self.monitors
                    .iter()
                    .position(|candidate| candidate == monitor)
                    .map(|index| FullscreenMonitor(index as isize + 1))
            });
        let changed = windows != self.windows || urgent != self.urgent;
        self.windows = windows;
        self.urgent = urgent;
        self.active = active;
        Ok(changed)
    }

    /// A wall-clock jump much larger than the poll interval means the
    /// machine slept (or the clock was set).
    fn observe_clock(&mut self) {
        let now = std::time::SystemTime::now();
        if let Some(previous) = self.last_wall_clock {
            let elapsed = now.duration_since(previous).unwrap_or_default();
            if elapsed > Duration::from_secs(30) {
                mark_display_event(|events| {
                    events.resumed = true;
                    events.clock_changed = true;
                });
            } else if previous > now {
                mark_display_event(|events| events.clock_changed = true);
            }
        }
        self.last_wall_clock = Some(now);
    }

    pub fn windows(&self) -> Vec<OwnedTaskWindow> {
        let mut windows = self.windows.values().cloned().collect::<Vec<_>>();
        windows.sort_by(|a, b| a.window_identity.cmp(&b.window_identity));
        windows
    }

    pub const fn fullscreen_monitor(&self) -> Option<FullscreenMonitor> {
        self.fullscreen_monitor
    }
}

impl Drop for TaskWindowInventory {
    fn drop(&mut self) {
        if self.owns_wake {
            let _ = TASKBAR_REFRESH_WAKE.try_with(|wake| *wake.borrow_mut() = None);
        }
    }
}

fn hook_event(code: u32, window: &OwnedTaskWindow) -> OwnedShellHookEvent {
    OwnedShellHookEvent {
        code,
        hwnd_identity: window.hwnd_identity,
        process_id: window.process_id.max(1),
        session_id: 1,
    }
}

/// Hides the dock while its monitor is gone or covered by the active
/// fullscreen window; returns `Some(hidden)` when the visibility changed.
pub fn reconcile_owned_taskbar_visibility(
    hwnd_identity: isize,
    monitor_attached: bool,
    fullscreen_monitor: Option<FullscreenMonitor>,
) -> Result<Option<bool>, String> {
    let window = x11::window_id(hwnd_identity)?;
    let connection = x11::connection()?;
    let covered = fullscreen_monitor.is_some_and(|FullscreenMonitor(index)| {
        let monitors = connection.monitors().unwrap_or_default();
        connection
            .geometry(window)
            .ok()
            .and_then(|rect| monitor_for_rect(&monitors, rect))
            .and_then(|monitor| monitors.iter().position(|candidate| candidate == monitor))
            .is_some_and(|position| position as isize + 1 == index)
    });
    let visible = monitor_attached && !covered;
    if connection.is_viewable(window) == visible {
        return Ok(None);
    }
    connection.set_mapped(window, visible)?;
    Ok(Some(!visible))
}

/// Top-level window under the pointer (0 for the root).
pub fn cursor_root_window() -> Result<isize, String> {
    let (_, _, child) = x11::connection()?.pointer()?;
    Ok(child as isize)
}

/// Makes the GPUI window a managed dock with struts on its recorded edge and
/// shows it at the given physical rectangle.
pub fn configure_and_show_taskbar_window(
    hwnd_identity: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let window = x11::window_id(hwnd_identity)?;
    let connection = x11::connection()?;
    let edge = DOCK_EDGES
        .lock()
        .ok()
        .and_then(|edges| edges.get(&hwnd_identity).copied())
        .unwrap_or(TaskbarEdge::Bottom);
    let rect = x11::Rect { x: left, y: top, width, height };
    connection.make_dock(window, rect, strut_for(edge), height, screen_rect(connection))
}

pub fn configure_and_show_popup_window(
    hwnd_identity: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let window = x11::window_id(hwnd_identity)?;
    let connection = x11::connection()?;
    connection.place(window, x11::Rect { x: left, y: top, width, height })?;
    connection.set_mapped(window, true)?;
    connection.raise(window)
}

pub fn promote_owned_popup_topmost(hwnd_identity: isize) -> Result<(), String> {
    x11::connection()?.raise(x11::window_id(hwnd_identity)?)
}

pub fn apply_window_action(hwnd_identity: isize, action: WindowAction) -> Result<(), String> {
    if let Some(id) = gnome_windows::extension_window_id(hwnd_identity) {
        return apply_gnome_window_action(id, action);
    }
    let window = x11::window_id(hwnd_identity)?;
    let connection = x11::connection()?;
    const ADD: u32 = 1;
    const REMOVE: u32 = 0;
    match action {
        WindowAction::Activate | WindowAction::RestoreAndActivate => connection.activate(window),
        WindowAction::Minimize => connection.minimize(window),
        WindowAction::Maximize => {
            connection.change_state(window, ADD, "_NET_WM_STATE_MAXIMIZED_VERT", Some("_NET_WM_STATE_MAXIMIZED_HORZ"))?;
            connection.activate(window)
        }
        WindowAction::Restore => {
            if connection.minimized(window) {
                connection.activate(window)
            } else {
                connection.change_state(window, REMOVE, "_NET_WM_STATE_MAXIMIZED_VERT", Some("_NET_WM_STATE_MAXIMIZED_HORZ"))
            }
        }
        WindowAction::Close => connection.close(window),
    }
}

fn apply_gnome_window_action(id: u64, action: WindowAction) -> Result<(), String> {
    match action {
        WindowAction::Activate | WindowAction::RestoreAndActivate => gnome_windows::call("Activate", id),
        WindowAction::Minimize => gnome_windows::call("Minimize", id),
        WindowAction::Maximize => {
            gnome_windows::call("Maximize", id)?;
            gnome_windows::call("Activate", id)
        }
        WindowAction::Restore => {
            let minimized = gnome_windows::window(id).is_some_and(|window| window.minimized);
            gnome_windows::call(if minimized { "Activate" } else { "Unmaximize" }, id)
        }
        WindowAction::Close => gnome_windows::call("Close", id),
    }
}

pub fn apply_window_action_to_owned_identity(
    hwnd_identity: isize,
    process_id: u32,
    window_identity: &str,
    action: WindowAction,
) -> Result<(), String> {
    let observed = snapshot_one(hwnd_identity).ok_or("task-window-retired")?;
    if observed.process_id != process_id || observed.window_identity != window_identity {
        return Err("task-window-identity-mismatch".into());
    }
    apply_window_action(hwnd_identity, action)
}

fn switchable_task_window(window_identity: &str) -> Result<OwnedTaskWindow, String> {
    let (pid, handle) = window_identity
        .strip_prefix("win:")
        .and_then(|identity| identity.split_once(':'))
        .ok_or("invalid-task-window-identity")?;
    let pid = pid.parse::<u32>().map_err(|_| "invalid-task-window-identity")?;
    let identity = u64::from_str_radix(handle, 16)
        .ok()
        .and_then(|value| isize::try_from(value).ok())
        .ok_or("invalid-task-window-identity")?;
    let observed = snapshot_one(identity).ok_or("task-window-retired")?;
    if observed.process_id != pid || observed.window_identity != window_identity {
        return Err("task-window-identity-mismatch".into());
    }
    if !observed.is_switchable() {
        return Err("task-window-no-longer-eligible".into());
    }
    Ok(observed)
}

/// `_NET_WM_ICON` pixels of a task window.
pub(crate) fn window_icon_pixels(hwnd_identity: isize, edge: u32) -> Option<shell_provider_protocol::IconData> {
    let (width, height, rgba) = x11::connection()
        .ok()?
        .icon(x11::window_id(hwnd_identity).ok()?, edge)?;
    let icon = shell_provider_protocol::IconData { width, height, rgba };
    if width <= edge && height <= edge {
        return Some(icon);
    }
    let image = image::RgbaImage::from_raw(width, height, icon.rgba)?;
    let scaled = image::imageops::resize(&image, edge, edge, image::imageops::FilterType::Triangle);
    Some(shell_provider_protocol::IconData {
        width: edge,
        height: edge,
        rgba: scaled.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launched_desktop_file_counts_only_for_the_launched_process() {
        use std::process::Command;
        let entry = std::env::temp_dir().join(format!("superdesktop-launched-{}.desktop", std::process::id()));
        std::fs::write(&entry, "[Desktop Entry]\nType=Application\nName=Fixture\nExec=true\n").unwrap();
        let spawn = |launcher: u32| {
            Command::new("sleep")
                .arg("5")
                .env("GIO_LAUNCHED_DESKTOP_FILE", &entry)
                .env("GIO_LAUNCHED_DESKTOP_FILE_PID", launcher.to_string())
                .spawn()
                .unwrap()
        };
        // Until exec, /proc still shows the parent's environment.
        let wait_for_exec = |child: &std::process::Child| {
            for _ in 0..200 {
                if std::fs::read_to_string(format!("/proc/{}/comm", child.id())).is_ok_and(|comm| comm.trim() == "sleep") {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let mut by_parent = spawn(std::process::id());
        let mut inherited = spawn(1);
        wait_for_exec(&by_parent);
        wait_for_exec(&inherited);
        assert_eq!(launched_desktop_file(by_parent.id()), Some(entry.clone()));
        assert_eq!(launched_desktop_file(inherited.id()), None);
        assert_eq!(launched_desktop_file(std::process::id()), None);
        for child in [&mut by_parent, &mut inherited] {
            let _ = child.kill();
            let _ = child.wait();
        }
        std::fs::remove_file(entry).unwrap();
    }

    fn window(identity: &str, minimized: bool) -> OwnedTaskWindow {
        OwnedTaskWindow {
            hwnd_identity: 1,
            process_id: 1,
            window_identity: identity.into(),
            application_identity: "/usr/share/applications/a.desktop".into(),
            title: "A".into(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized,
            foreground: false,
        }
    }

    #[test]
    fn primary_outcome_matches_windows_taskbar_semantics() {
        assert_eq!(TaskPrimaryOutcome::for_window(true, false), TaskPrimaryOutcome::Minimized);
        assert_eq!(TaskPrimaryOutcome::for_window(false, false), TaskPrimaryOutcome::Activated);
        assert_eq!(TaskPrimaryOutcome::for_window(true, true), TaskPrimaryOutcome::RestoredAndActivated);
    }

    #[test]
    fn shelf_keeps_minimized_windows_listed() {
        let mut shelf = MinimizedWindowShelf::default();
        let windows = vec![window("win:1:a", true)];
        let report = shelf.reconcile_with(&windows, |_| Ok(MinimizedShelfOutcome::AlreadyShelved));
        assert_eq!(report.newly_shelved, vec!["win:1:a".to_owned()]);
        assert_eq!(shelf.task_windows(windows).len(), 1);
    }

    #[test]
    fn invalid_switch_identities_are_rejected() {
        assert!(switchable_task_window("bogus").is_err());
        assert!(switchable_task_window("win:x:1").is_err());
        assert!(switchable_task_window("win:1:zz").is_err());
    }

    #[test]
    fn monitor_lookup_uses_window_center() {
        let monitors = vec![
            x11::MonitorInfo { name: "A".into(), primary: true, bounds: x11::Rect { x: 0, y: 0, width: 100, height: 100 }, millimeters: (0, 0) },
            x11::MonitorInfo { name: "B".into(), primary: false, bounds: x11::Rect { x: 100, y: 0, width: 100, height: 100 }, millimeters: (0, 0) },
        ];
        let rect = x11::Rect { x: 90, y: 10, width: 40, height: 10 };
        assert_eq!(monitor_for_rect(&monitors, rect).unwrap().name, "B");
        let outside = x11::Rect { x: 500, y: 500, width: 1, height: 1 };
        assert_eq!(monitor_for_rect(&monitors, outside).unwrap().name, "A");
    }
}
