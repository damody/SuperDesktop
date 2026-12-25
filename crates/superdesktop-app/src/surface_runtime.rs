use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use desktop_ui::{
    AccessibleAction, AccessibleNode, DeletePolicy, DesktopItem, DesktopOperation,
    DesktopOperationController, DesktopOperationRequest, DesktopOperationTerminal,
    DesktopTransferStatus, DesktopView, ImageSize, MenuModel, TransferIntent,
    execute_desktop_operation, load_wallpaper_for_viewport,
};
use gpui::{
    App, AppContext, Bounds, EntityInputHandler, Window, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, point, px, size,
};
use platform_win::common::{
    appbar_shell_hook::{
        ControlledShellCapability, OwnedShellHookEvent, ScreenRect, system_attention_cadence_ms,
    },
    desktop::{configure_and_show_desktop_window, current_wallpaper_path},
    explorer_recovery::trusted_explorer_shell_present,
    native_taskbar::{
        NativeTaskbarLease, allow_foreground_handoff, explorer_taskbar_present,
        place_compatibility_taskbar, unregister_taskbar_startup,
    },
    monitor_dpi_start::{MonitorRecord, enable_per_monitor_v2, snapshot_real_monitors},
    shell_hotkey::ShellHotkeyAction,
    taskbar::{
        FullscreenMonitor, MinimizedWindowShelf, OwnedTaskWindow, TaskWindowInventory,
        configure_and_show_taskbar_window,
        enumerate_task_windows, move_owned_taskbar_client, owned_taskbar_resize_active, owned_window_client_rect,
        physical_cursor_position,
        post_owned_taskbar_reveal, promote_owned_popup_topmost, reconcile_owned_taskbar_visibility,
        set_owned_taskbar_auto_hide_clip, set_owned_taskbar_dock, set_owned_taskbar_edge_clip,
        snapshot_task_windows, take_owned_taskbar_display_events, task_window_monitor_name,
    },
    taskbar_status::{LocalDateTime, local_date_time_with_next_second},
    virtual_desktop::VirtualDesktopMembership,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use settings_store::{
    DesktopSortDirection, DesktopSortKey, EmptyAreaAction, TaskGroupClick, TaskbarAlignment, TaskbarEdge, TaskbarSearchMode, TaskbarSettings,
};
use shell_provider_protocol::{
    CURRENT_PROTOCOL, CommandDescriptor, CommandId, CommandRisk, Envelope, IconData, IconKey,
    JumpListRequest, MenuContext, MenuEnumeration, MenuInvocation, NotificationEvent,
    NotificationEventKind, NotificationHostResponse, NotificationMutation, ProviderRequest,
    ResponseBody, StatusAvailability, SystemStatusCommand,
    SystemStatusCommandRequest, SystemStatusHostRequest, SystemStatusHostResponse,
    SystemStatusSnapshot, SystemStatusTerminalKind, TaskbarApplicationBadge, TaskbarBadgeValue,
    TaskbarProgressKind,
    TaskbarWindowState, TerminalKind, reduce_group_progress,
};
use explorer_i18n::Catalog;
use taskbar_ui::{
    AccessibleTask, AltTabView, AutoHideEffect, AutoHideInput, AutoHideState, CoreStatus,
    FlyoutAction, HOVER_PREVIEW_CLOSE_GRACE_MS, HOVER_PREVIEW_DELAY_MS,
    HoverPreviewController, JumpListModel, JumpListView, LauncherInvocation, NotificationAreaModel,
    NotificationCenterAction, NotificationOverflowView, PreviewCard, ProgressState, ProviderState,
    ShowDesktopObservation, ShowDesktopPlan, ShowDesktopSession, ShowDesktopTarget, StartActions,
    StartIconBatch, StartPowerAction, StartRenderProbe, StartResizeLimits, StartSnapshot, StartTaskbarPinActions, StartView, StatusRegion,
    SystemControlContextCommand, SystemControlContextKind, SystemControlContextView,
    SystemFlyoutKind, SystemFlyoutPresentation, SystemFlyoutTheme, SystemFlyoutView,
    SystemPerformanceView, SystemStatusAction, TaskAction, TaskBadge, TaskFlyoutView, TaskViewEffect, TaskViewModel, TaskViewSurface,
    TaskGesture, TaskbarAreaGesture, TaskbarCallbacks, TaskbarContextCommand, TaskbarContextView, TaskbarLayout, TaskbarSessionMode, TaskbarSettingId,
    TaskbarSettingsEffect, TaskbarSettingsView, TaskbarView, TestClock, WindowsGuiMetrics,
    auto_hide_endpoints_for_edge, live_desktop_catalog, reduce_auto_hide, reset_live_desktop_catalog, resolve_desktop_locale,
};

use crate::{
    notification_client::{NotificationClient, NotificationPresentation, NotificationRefresh},
    provider_client::ProviderClient,
    status_client::{StatusReconciler, SystemStatusClient},
    taskbar_state_client::{TaskbarStateClient, TaskbarStateReconciler, TaskbarStateUpdate},
};

static NEXT_PROVIDER_REQUEST: AtomicU64 = AtomicU64::new(1);
const ICON_CACHE_LIMIT: usize = 2_048;
const HSHELL_WINDOWDESTROYED: u32 = 2;
const HSHELL_WINDOWACTIVATED: u32 = 4;
const HSHELL_RUDEAPPACTIVATED: u32 = 0x8004;
const HSHELL_FLASH: u32 = 0x8006;
const DEFAULT_FLASH_EDGES: u8 = 14;

const MAX_QUEUED_STATUS_COMMANDS: usize = 32;
const PINNED_TASK_PREFIX: &str = "task-pin:";

struct StartShortcutVerification {
    query: String,
    command: String,
    marker: &'static str,
}

fn run_start_search_verification(
    cx: &App,
    start_slot: Rc<RefCell<Option<gpui::WindowHandle<StartView>>>>,
    taskbar: gpui::WindowHandle<TaskbarView>,
    shortcut: Option<StartShortcutVerification>,
    expected_application: Option<String>,
) {
    let expect_index = shortcut.is_none()
        && std::env::var_os("SUPERDESKTOP_VERIFICATION_NO_INDEX").is_none();
    let diagnostic = "start:search-verification";
    let application = cx.to_async();
    let background = cx.background_executor().clone();
    cx.foreground_executor()
        .spawn(async move {
            let query = shortcut.as_ref().map_or("notepad.exe", |target| target.query.as_str());
            let opened = application.try_update(|app| {
                let callback = taskbar
                    .update(app, |view, _, _| {
                        view.callbacks
                            .as_ref()
                            .map(|callbacks| Rc::clone(&callbacks.start))
                    })
                    .ok()
                    .flatten()?;
                callback(LauncherInvocation::FocusSearch, app);
                let start = (*start_slot.borrow())?;
                start.update(app, |view, window, cx| {
                    view.replace_text_in_range(None, query, window, cx);
                })
                .ok()?;
                Some(start)
            });
            let Ok(Some(start)) = opened else {
                report_error(diagnostic, "could not enter query");
                return;
            };
            let started = Instant::now();
            let deadline = started + Duration::from_secs(3);
            let mut local_seen = false;
            let mut index_seen = false;
            let mut application_seen = expected_application.is_none();
            while Instant::now() < deadline {
                let result = application.try_update(|app| {
                    start.update(app, |view, _, _| {
                        let results = view.search_results();
                        if let Some(target) = &shortcut {
                            let found = results.iter().any(|result| {
                                result.title == query && result.activation.id.0 == target.command
                            });
                            return (found, false, false);
                        }
                        let application = expected_application.as_ref().is_some_and(|expected| {
                            results.iter().any(|result| {
                                result.category == shell_provider_protocol::SearchCategory::Application
                                    && result.activation.id.0 == *expected
                            })
                        });
                        let mut files = results.iter().filter(|result| {
                            result.category == shell_provider_protocol::SearchCategory::File
                        });
                        let local = files
                            .clone()
                            .any(|result| result.title == "notepad.exe.fixture");
                        let indexed = files.any(|result| result.title.eq_ignore_ascii_case(query));
                        (local, indexed, application)
                    })
                    .ok()
                });
                let Ok(Some((local, indexed, application))) = result else {
                    report_error(diagnostic, "could not read results");
                    return;
                };
                if indexed && !expect_index {
                    report_error(diagnostic, "unexpected indexed result");
                    return;
                }
                if indexed && !index_seen {
                    index_seen = true;
                    trace_action(&format!(
                        "start:indexed-result-ms:{}",
                        started.elapsed().as_millis()
                    ));
                }
                if local && !local_seen {
                    if let Some(target) = &shortcut {
                        trace_action(&format!(
                            "{}:{}",
                            target.marker,
                            started.elapsed().as_millis()
                        ));
                        return;
                    }
                    local_seen = true;
                    trace_action(&format!(
                        "start:local-result-ms:{}",
                        started.elapsed().as_millis()
                    ));
                }
                if application && !application_seen {
                    application_seen = true;
                    trace_action(&format!(
                        "start:application-result-ms:{}",
                        started.elapsed().as_millis()
                    ));
                }
                if local_seen && index_seen && application_seen {
                    trace_action("start:indexed-search-verification-complete");
                    return;
                }
                background.timer(Duration::from_millis(15)).await;
            }
            if !expect_index && local_seen && application_seen {
                trace_action("start:indexed-search-verification-complete");
            } else {
                report_error(diagnostic, "expected results did not arrive");
            }
        })
        .detach();
}

#[derive(Clone)]
struct SystemStatusCommands {
    pending: Arc<Mutex<VecDeque<SystemStatusCommand>>>,
    wake: SyncSender<()>,
    refresh_requested: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl SystemStatusCommands {
    fn channel() -> (Self, mpsc::Receiver<()>) {
        let (wake, receiver) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let refresh_requested = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        (Self { pending, wake, refresh_requested, stopped }, receiver)
    }

    fn request_refresh(&self) {
        self.refresh_requested.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    fn submit(&self, command: SystemStatusCommand) -> Result<(), &'static str> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("status-command-worker-unavailable");
        }
        let mut pending = self.pending.lock().map_err(|_| "status-command-queue-poisoned")?;
        if let (SystemStatusCommand::SetVolume { .. }, Some(last @ SystemStatusCommand::SetVolume { .. })) =
            (&command, pending.back_mut())
        {
            *last = command;
        } else {
            if pending.len() >= MAX_QUEUED_STATUS_COMMANDS {
                return Err("status-command-queue-full");
            }
            pending.push_back(command);
        }
        match self.wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Disconnected(())) => Err("status-command-worker-unavailable"),
        }
    }
}

#[derive(Clone, Debug)]
struct WindowAttention {
    process_id: u32,
    phase_on: bool,
    steady: bool,
    remaining_edges: u8,
    next_edge: Instant,
}

#[derive(Default)]
struct AttentionRuntime {
    windows: BTreeMap<isize, WindowAttention>,
}

#[derive(Default)]
struct ProviderRefreshBatch {
    notification: Option<Result<NotificationHostResponse, String>>,
    status: Option<Result<SystemStatusHostResponse, String>>,
    taskbar: Option<Result<TaskbarStateUpdate, String>>,
}

impl AttentionRuntime {
    fn apply(&mut self, event: OwnedShellHookEvent, now: Instant) -> bool {
        match event.code {
            HSHELL_FLASH if event.hwnd_identity != 0 && event.process_id != 0 => {
                if self.windows.get(&event.hwnd_identity).is_some_and(|state| {
                    state.process_id == event.process_id
                }) {
                    return false;
                }
                let cadence = Duration::from_millis(u64::from(system_attention_cadence_ms()));
                self.windows.insert(
                    event.hwnd_identity,
                    WindowAttention {
                        process_id: event.process_id,
                        phase_on: true,
                        steady: false,
                        remaining_edges: DEFAULT_FLASH_EDGES,
                        next_edge: now + cadence,
                    },
                );
                true
            }
            HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED | HSHELL_WINDOWDESTROYED => {
                self.windows.remove(&event.hwnd_identity).is_some()
            }
            _ => false,
        }
    }

    fn next_edge(&self) -> Option<Instant> {
        self.windows
            .values()
            .filter(|state| !state.steady)
            .map(|state| state.next_edge)
            .min()
    }

    fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for state in self.windows.values_mut() {
            if state.steady || now < state.next_edge {
                continue;
            }
            let was_on = state.phase_on;
            let cadence = Duration::from_millis(u64::from(system_attention_cadence_ms()));
            while !state.steady && now >= state.next_edge {
                state.phase_on = !state.phase_on;
                state.remaining_edges = state.remaining_edges.saturating_sub(1);
                state.next_edge += cadence;
                if state.remaining_edges == 0 {
                    state.phase_on = true;
                    state.steady = true;
                }
            }
            changed |= state.phase_on != was_on || state.steady;
        }
        changed
    }

    fn active_windows(&self) -> BTreeSet<(isize, u32)> {
        self.windows
            .iter()
            .map(|(hwnd, state)| (*hwnd, state.process_id))
            .collect()
    }

    fn visual_for(&self, stable_id: &str) -> (bool, bool) {
        let windows = task_hwnd(stable_id)
            .into_iter()
            .chain(group_window_ids(stable_id))
            .collect::<Vec<_>>();
        let states = windows
            .iter()
            .filter_map(|hwnd| self.windows.get(hwnd))
            .collect::<Vec<_>>();
        (
            states.iter().any(|state| state.phase_on),
            states.iter().any(|state| state.steady),
        )
    }
}

fn prune_icon_cache(
    cache: &mut BTreeMap<String, Option<IconData>>,
    live: &std::collections::BTreeSet<String>,
) {
    cache.retain(|key, _| live.contains(key));
    while cache.len() > ICON_CACHE_LIMIT {
        cache.pop_first();
    }
}

#[derive(Clone, Debug, Default)]
struct ProductionTransferSnapshot {
    status: Option<DesktopTransferStatus>,
    active_correlations: Vec<shell_core::CorrelationId>,
    terminals: Vec<(shell_core::CorrelationId, DesktopOperationTerminal)>,
    refresh_pending: bool,
}

#[derive(Clone)]
struct ProductionTransferRuntime {
    active: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    snapshot: Arc<Mutex<ProductionTransferSnapshot>>,
    changed: async_channel::Sender<()>,
}

impl ProductionTransferRuntime {
    fn channel() -> (Self, async_channel::Receiver<()>) {
        // A single pending signal represents all changes in the shared snapshot.
        let (changed, receiver) = async_channel::bounded(1);
        (
            Self {
                active: Arc::new(AtomicBool::new(false)),
                cancelled: Arc::new(AtomicBool::new(false)),
                snapshot: Arc::new(Mutex::new(ProductionTransferSnapshot::default())),
                changed,
            },
            receiver,
        )
    }

    fn start(&self, requests: Vec<(DesktopOperationRequest, Vec<PathBuf>, String)>) -> bool {
        if requests.is_empty() {
            return false;
        }
        if self
            .active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            if let Ok(mut snapshot) = self.snapshot.lock() {
                snapshot
                    .terminals
                    .extend(requests.into_iter().map(|(request, _, _)| {
                        (request.correlation_id, DesktopOperationTerminal::Failed)
                    }));
                let _ = self.changed.try_send(());
            }
            return false;
        }
        self.cancelled.store(false, Ordering::Release);
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.status = Some(DesktopTransferStatus {
                label: requests[0].2.clone(),
                completed_bytes: 0,
                total_bytes: 0,
                cancellable: true,
            });
            snapshot.active_correlations = requests
                .iter()
                .map(|(request, _, _)| request.correlation_id)
                .collect();
        }
        let _ = self.changed.try_send(());
        let active = Arc::clone(&self.active);
        let cancelled = Arc::clone(&self.cancelled);
        let snapshot = Arc::clone(&self.snapshot);
        let changed = self.changed.clone();
        std::thread::spawn(move || {
            let mut requests = requests.into_iter();
            while let Some((request, roots, label)) = requests.next() {
                let progress = Arc::clone(&snapshot);
                let cancel = Arc::clone(&cancelled);
                let progress_changed = changed.clone();
                let mut next_progress = Instant::now();
                let terminal =
                    execute_desktop_operation(&request, &roots, move |completed, total| {
                        let now = Instant::now();
                        if now >= next_progress && let Ok(mut current) = progress.lock() {
                            next_progress = now + Duration::from_millis(50);
                            current.status = Some(DesktopTransferStatus {
                                label: label.clone(),
                                completed_bytes: completed,
                                total_bytes: total,
                                cancellable: true,
                            });
                            let _ = progress_changed.try_send(());
                        }
                        !cancel.load(Ordering::Acquire)
                    });
                if let Ok(mut current) = snapshot.lock() {
                    current.terminals.push((request.correlation_id, terminal));
                }
                if terminal != DesktopOperationTerminal::Succeeded {
                    let remaining_terminal = if terminal == DesktopOperationTerminal::Cancelled {
                        DesktopOperationTerminal::Cancelled
                    } else {
                        DesktopOperationTerminal::Failed
                    };
                    if let Ok(mut current) = snapshot.lock() {
                        current.terminals.extend(
                            requests.map(|(request, _, _)| {
                                (request.correlation_id, remaining_terminal)
                            }),
                        );
                    }
                    break;
                }
                let _ = changed.try_send(());
            }
            if let Ok(mut current) = snapshot.lock() {
                current.status = None;
                current.active_correlations.clear();
                current.refresh_pending = true;
            }
            active.store(false, Ordering::Release);
            let _ = changed.try_send(());
        });
        true
    }

    fn cancel(&self) -> Vec<shell_core::CorrelationId> {
        self.cancelled.store(true, Ordering::Release);
        self.snapshot
            .lock()
            .map(|snapshot| snapshot.active_correlations.clone())
            .unwrap_or_default()
    }
}

fn trace_action(action: &str) {
    let recoverable_warning = action == "taskbar:appbar-unavailable-owned-shell";
    if !recoverable_warning
        && !action.starts_with("error:")
        && ["error", "failed", "rejected", "unavailable", "exhausted"]
            .iter()
            .any(|marker| action.contains(marker))
    {
        eprintln!("SuperDesktop error: {action}");
    }
    let Some(path) = std::env::var_os("SUPERDESKTOP_ACTION_TRACE") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        use std::io::Write;
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or_default();
        let _ = writeln!(file, "{millis} {action}");
    }
}

fn report_error(context: &str, error: impl std::fmt::Display) {
    eprintln!("SuperDesktop error [{context}]: {error}");
    trace_action(&format!("error:{context}:{error}"));
}

fn promote_owned_context_popup(window: &mut Window, kind: &str) -> bool {
    let promoted = hwnd(window)
        .map_err(str::to_owned)
        .and_then(promote_owned_popup_topmost);
    match promoted {
        Ok(()) => {
            trace_action(&format!("{kind}:topmost-established"));
            true
        }
        Err(error) => {
            report_error(&format!("{kind}:topmost"), error);
            window.remove_window();
            false
        }
    }
}

fn force_appbar_unavailable_for_verification() -> bool {
    std::env::var_os("SUPERDESKTOP_VERIFICATION_SURFACE").is_some()
        && std::env::var("SUPERDESKTOP_TEST_FORCE_APPBAR_UNAVAILABLE").as_deref() == Ok("1")
}

fn guard_ui_action(context: &str, action: impl FnOnce()) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action)) {
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        report_error(context, format!("panic contained: {message}"));
    }
}

fn trace_rendered_frame() {
    static LAST_PREVIEW_TRACE: AtomicU64 = AtomicU64::new(0);
    if std::env::var_os("SUPERDESKTOP_ACTION_TRACE").is_none() {
        return;
    }
    if std::env::var_os("SUPERDESKTOP_VERIFICATION_SURFACE").is_none() {
        let now = unix_time_ms();
        if LAST_PREVIEW_TRACE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |previous| {
                (now.saturating_sub(previous) >= 1000).then_some(now)
            })
            .is_err()
        {
            return;
        }
    }
    trace_action("frame-visible");
    let (icons, _) = gpui::compressed_gpu_cache_stats();
    if icons.uploads > 0 {
        trace_action("icon:bc7-gpu-uploaded");
    }
}

fn launch_superexplorer() {
    launch_superexplorer_at(None);
}

fn resolve_superexplorer() -> Result<explorer_bridge::ResolvedExecutable, String> {
    let current = std::env::current_exe().ok();
    let adjacent = current
        .as_ref()
        .and_then(|path| path.parent().map(|parent| parent.join(format!("SuperExplorer{}", std::env::consts::EXE_SUFFIX))))
        .unwrap_or_else(|| PathBuf::from(r"C:\missing\SuperExplorer.exe"));
    let developer_release = current
        .as_ref()
        .and_then(|path| {
            path.ancestors()
                .find(|ancestor| {
                    ancestor
                        .file_name()
                        .is_some_and(|name| name == "SuperDesktop")
                })
                .and_then(Path::parent)
        })
        .map(|workspace| {
            let release = workspace.join(format!("target/release/SuperExplorer{}", std::env::consts::EXE_SUFFIX));
            if release.is_file() {
                release
            } else {
                workspace.join(format!("target/debug/SuperExplorer{}", std::env::consts::EXE_SUFFIX))
            }
        })
        .unwrap_or_else(|| adjacent.clone());
    let resolver = explorer_bridge::ExecutableResolver {
        setting: std::env::var_os("SUPEREXPLORER_PATH").map(PathBuf::from),
        developer_release,
        adjacent,
    };
    resolver
        .resolve_with_installations(
            platform_win::common::desktop::registered_superexplorer_executables(),
        )
        .map(|(resolved, _)| resolved)
        .map_err(|trace| {
            format!(
                "SuperExplorer resolver rejected all candidates: {:?}",
                trace.decisions
            )
        })
}

struct DownloadsRevealResident(std::process::Child);

impl DownloadsRevealResident {
    fn start(executable: &Path) -> Option<Self> {
        use std::process::{Command, Stdio};

        match Command::new(executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                trace_action("downloads-reveal:resident-started");
                Some(Self(child))
            }
            Err(error) => {
                report_error("downloads-reveal:start", error);
                None
            }
        }
    }
}

impl Drop for DownloadsRevealResident {
    fn drop(&mut self) {
        // The shell owns the only writer. Process exit also closes it, so
        // Guardian can restore Explorer without inheriting another handle.
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(500);
        while matches!(self.0.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = self.0.kill();
                let _ = self.0.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

struct DownloadsRevealSupervisor {
    shutdown: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DownloadsRevealSupervisor {
    fn start() -> Option<Self> {
        let executable = resolve_superexplorer().ok()?.path;
        let helper = executable.with_file_name(format!("superexplorer-shell-reveal{}", std::env::consts::EXE_SUFFIX));
        let resolved = helper.canonicalize().ok()?;
        if resolved.parent() != executable.parent() || !resolved.is_file() {
            return None;
        }
        Self::start_worker(Duration::from_secs(5), move || {
            DownloadsRevealResident::start(&resolved)
        })
    }

    fn start_worker(
        retry_interval: Duration,
        mut start: impl FnMut() -> Option<DownloadsRevealResident> + Send + 'static,
    ) -> Option<Self> {
        let (shutdown, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("downloads-reveal-supervisor".into())
            .spawn(move || {
                let mut resident: Option<DownloadsRevealResident> = None;
                while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    if resident.as_mut().is_some_and(|helper| {
                        helper.0.try_wait().is_ok_and(|status| status.is_some())
                    }) {
                        trace_action("downloads-reveal:resident-exited");
                        resident = None;
                    }
                    if resident.is_none() {
                        resident = start();
                    }
                    if !matches!(
                        receiver.recv_timeout(retry_interval),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            });
        match worker {
            Ok(worker) => Some(Self {
                shutdown,
                worker: Some(worker),
            }),
            Err(error) => {
                report_error("downloads-reveal:supervisor", error);
                None
            }
        }
    }
}

impl Drop for DownloadsRevealSupervisor {
    fn drop(&mut self) {
        let _ = self.shutdown.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn launch_superexplorer_at(initial_path: Option<&Path>) {
    launch_superexplorer_with(|resolved| match initial_path {
        Some(path) => explorer_bridge::build_folder_launch(resolved, path),
        None => Ok(explorer_bridge::build_default_launch(resolved)),
    });
}

fn launch_superexplorer_with(
    build: impl FnOnce(
        &explorer_bridge::ResolvedExecutable,
    ) -> Result<explorer_bridge::LaunchSpec, &'static str>,
) -> bool {
    let Ok(resolved) = resolve_superexplorer() else {
        trace_action("superexplorer:resolver-unavailable");
        return false;
    };
    let spec = match build(&resolved) {
        Ok(spec) => spec,
        Err(reason) => {
            trace_action(&format!("superexplorer:{reason}"));
            return false;
        }
    };
    match explorer_bridge::ProcessLauncher.launch(&spec) {
        explorer_bridge::LaunchOutcome::Launched { .. } => {
            trace_action("superexplorer:launched");
            true
        }
        explorer_bridge::LaunchOutcome::ValidationFailed(_) => {
            trace_action("superexplorer:validation-failed");
            false
        }
        explorer_bridge::LaunchOutcome::SpawnFailed(_) => {
            trace_action("superexplorer:spawn-failed");
            false
        }
    }
}

struct PendingSuperExplorerFocus {
    process_id: u32,
    executable: PathBuf,
    deadline: Instant,
}

fn focus_superexplorer_window(executable: &Path, process_id: Option<u32>) -> Result<bool, String> {
    let executable = executable
        .canonicalize()
        .map_err(|error| format!("SuperExplorer canonical path failed: {error}"))?
        .to_string_lossy()
        .to_ascii_lowercase();
    let windows = snapshot_task_windows()?;
    let candidate = windows.into_iter().find(|window| {
        if window.tool_window || window.cloaked || window.owned_transient {
            return false;
        }
        if process_id.is_some_and(|process_id| window.process_id == process_id) {
            return true;
        }
        PathBuf::from(&window.application_identity)
            .canonicalize()
            .is_ok_and(|observed| observed.to_string_lossy().to_ascii_lowercase() == executable)
    });
    let Some(candidate) = candidate else {
        return Ok(false);
    };
    platform_win::common::taskbar::apply_window_action(
        candidate.hwnd_identity,
        platform_win::common::taskbar::WindowAction::RestoreAndActivate,
    )?;
    Ok(true)
}

fn request_superexplorer_foreground() -> Option<PendingSuperExplorerFocus> {
    let resolved = match resolve_superexplorer() {
        Ok(resolved) => resolved,
        Err(error) => {
            report_error("win-e:resolve", error);
            return None;
        }
    };
    let spec = explorer_bridge::build_win_e_launch(&resolved);
    match explorer_bridge::ProcessLauncher.launch(&spec) {
        explorer_bridge::LaunchOutcome::Launched { process_id } => {
            trace_action("win-e:superexplorer-launched");
            Some(PendingSuperExplorerFocus {
                process_id,
                executable: resolved.path,
                deadline: Instant::now() + Duration::from_secs(3),
            })
        }
        explorer_bridge::LaunchOutcome::ValidationFailed(error) => {
            report_error("win-e:launch-validation", error);
            None
        }
        explorer_bridge::LaunchOutcome::SpawnFailed(error) => {
            report_error("win-e:launch", error);
            None
        }
    }
}

#[derive(Default)]
struct DesktopNamespaceRuntime {
    items: BTreeMap<String, DesktopItem>,
    allowed_roots: Vec<PathBuf>,
    user_root: Option<PathBuf>,
    icon_cache: BTreeMap<String, Option<IconData>>,
}

const DESKTOP_GRID_ORIGIN: f32 = 8.0;
const DESKTOP_GRID_CELL_WIDTH: f32 = 104.0;
const DESKTOP_GRID_CELL_HEIGHT: f32 = 112.0;
const DESKTOP_GRID_ROWS: usize = 8;

fn desktop_items_overlap(left: (f32, f32), right: (f32, f32)) -> bool {
    left.0 < right.0 + DESKTOP_GRID_CELL_WIDTH
        && left.0 + DESKTOP_GRID_CELL_WIDTH > right.0
        && left.1 < right.1 + DESKTOP_GRID_CELL_HEIGHT
        && left.1 + DESKTOP_GRID_CELL_HEIGHT > right.1
}

fn reconcile_desktop_item_positions(
    nodes: &[AccessibleNode],
    persisted: &BTreeMap<String, (f32, f32)>,
) -> BTreeMap<String, (f32, f32)> {
    let mut occupied = Vec::with_capacity(nodes.len());
    let mut reconciled = BTreeMap::new();
    for (index, node) in nodes.iter().enumerate() {
        let default = (
            DESKTOP_GRID_ORIGIN + (index / DESKTOP_GRID_ROWS) as f32 * DESKTOP_GRID_CELL_WIDTH,
            DESKTOP_GRID_ORIGIN + (index % DESKTOP_GRID_ROWS) as f32 * DESKTOP_GRID_CELL_HEIGHT,
        );
        let candidate = persisted.get(&node.stable_id).copied().unwrap_or(default);
        let position = if occupied
            .iter()
            .copied()
            .any(|other| desktop_items_overlap(candidate, other))
        {
            let available = (0..)
                .map(|slot| {
                    (
                        DESKTOP_GRID_ORIGIN
                            + (slot / DESKTOP_GRID_ROWS) as f32 * DESKTOP_GRID_CELL_WIDTH,
                        DESKTOP_GRID_ORIGIN
                            + (slot % DESKTOP_GRID_ROWS) as f32 * DESKTOP_GRID_CELL_HEIGHT,
                    )
                })
                .find(|candidate| {
                    !occupied
                        .iter()
                        .copied()
                        .any(|other| desktop_items_overlap(*candidate, other))
                });
            match available {
                Some(position) => position,
                None => {
                    report_error(
                        "desktop:grid",
                        "no free desktop grid position; retaining the default position",
                    );
                    default
                }
            }
        } else {
            candidate
        };
        occupied.push(position);
        reconciled.insert(node.stable_id.clone(), position);
    }
    reconciled
}

fn desktop_item_key(item: &DesktopItem) -> String {
    format!("desktop-item:{}", item.identity.as_str())
}

fn refresh_desktop_namespace(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    monitor: &str,
    sort_key: DesktopSortKey,
    sort_direction: DesktopSortDirection,
) -> Vec<AccessibleNode> {
    let mut icon_cache = std::mem::take(&mut runtime.borrow_mut().icon_cache);
    let fixed_path = superexplorer_executable();
    let fixed_key = fixed_path.as_ref().map_or_else(
        || "fixed:superexplorer".to_owned(),
        |path| format!("fixed:{}", path.to_string_lossy().to_lowercase()),
    );
    let fixed_icon = icon_cache
        .entry(fixed_key.clone())
        .or_insert_with(|| {
            fixed_path
                .as_deref()
                .and_then(|path| platform_win::common::icon::shell_icon_for_path(path, 48))
        })
        .clone();
    trace_action(if fixed_icon.is_some() {
        "superexplorer:icon-resolved"
    } else {
        "superexplorer:icon-unavailable"
    });
    let mut nodes = vec![fixed_node(monitor, fixed_icon)];
    let Ok((user_root, public_root)) = platform_win::common::desktop::known_desktop_roots() else {
        prune_icon_cache(&mut icon_cache, &std::iter::once(fixed_key).collect());
        runtime.borrow_mut().icon_cache = icon_cache;
        trace_action("desktop:root-resolution-failed");
        return nodes;
    };
    let Ok(entries) = platform_win::common::desktop::enumerate_known_desktops() else {
        prune_icon_cache(&mut icon_cache, &std::iter::once(fixed_key).collect());
        runtime.borrow_mut().icon_cache = icon_cache;
        trace_action("desktop:enumeration-failed");
        return nodes;
    };
    let mut items = BTreeMap::new();
    let mut allowed_roots = vec![user_root.clone(), public_root];
    for entry in entries {
        let Some(parent) = entry.canonical_path.parent().map(Path::to_path_buf) else {
            continue;
        };
        if !allowed_roots.contains(&parent) {
            allowed_roots.push(parent);
        }
        let Ok(item) = DesktopItem::try_from(entry) else {
            continue;
        };
        if item.capabilities.hidden || item.capabilities.system {
            continue;
        }
        let key = desktop_item_key(&item);
        let icon_key = item.icon.source_key.to_lowercase();
        let icon = icon_cache
            .entry(icon_key.clone())
            .or_insert_with(|| {
                platform_win::common::icon::shell_icon_for_path(
                    Path::new(&item.activation_token),
                    48,
                )
            })
            .clone();
        nodes.push(AccessibleNode {
            stable_id: key.clone(),
            name: item.display_name.clone(),
            icon,
            role: "button",
            selected: false,
            focused: false,
            actions: vec![
                AccessibleAction::Focus,
                AccessibleAction::Select,
                AccessibleAction::Invoke,
            ],
            message_key: None,
        });
        items.insert(key, item);
    }
    nodes[1..].sort_by(|left, right| {
        let properties = |stable_id: &str| {
            let path = items
                .get(stable_id)
                .map(|item| PathBuf::from(&item.activation_token));
            let metadata = path.as_ref().and_then(|path| std::fs::metadata(path).ok());
            let kind = path.as_ref().map_or_else(String::new, |path| {
                if metadata.as_ref().is_some_and(std::fs::Metadata::is_dir) {
                    "folder".into()
                } else {
                    path.extension()
                        .map(|value| value.to_string_lossy().to_lowercase())
                        .unwrap_or_default()
                }
            });
            let size = metadata.as_ref().map_or(0, std::fs::Metadata::len);
            let modified = metadata
                .and_then(|value| value.modified().ok())
                .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |value| value.as_millis());
            (kind, size, modified)
        };
        let (left_kind, left_size, left_modified) = properties(&left.stable_id);
        let (right_kind, right_size, right_modified) = properties(&right.stable_id);
        let primary = match sort_key {
            DesktopSortKey::Name => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
            DesktopSortKey::Kind => left_kind.cmp(&right_kind),
            DesktopSortKey::Size => left_size.cmp(&right_size),
            DesktopSortKey::Modified => left_modified.cmp(&right_modified),
        };
        let primary = if sort_direction == DesktopSortDirection::Descending {
            primary.reverse()
        } else {
            primary
        };
        primary.then_with(|| left.stable_id.cmp(&right.stable_id))
    });
    let live_icon_keys = items
        .values()
        .map(|item| item.icon.source_key.to_lowercase())
        .chain(std::iter::once(fixed_key))
        .collect::<std::collections::BTreeSet<_>>();
    prune_icon_cache(&mut icon_cache, &live_icon_keys);
    *runtime.borrow_mut() = DesktopNamespaceRuntime {
        items,
        allowed_roots,
        user_root: Some(user_root),
        icon_cache,
    };
    trace_action("desktop:refreshed");
    nodes
}

fn activate_desktop_item(runtime: &Rc<RefCell<DesktopNamespaceRuntime>>, stable_id: &str) {
    let item = runtime.borrow().items.get(stable_id).cloned();
    let Some(item) = item else {
        trace_action("desktop:activation-stale");
        return;
    };
    let path = PathBuf::from(&item.activation_token);
    if item.capabilities.folder {
        launch_superexplorer_at(Some(&path));
    } else {
        match platform_win::common::desktop::launch_association(&path) {
            Ok(platform_win::common::desktop::AssociationAdmission::Launched) => {
                trace_action("desktop:association-launched")
            }
            Ok(platform_win::common::desktop::AssociationAdmission::ValidationFailed) => {
                trace_action("desktop:association-validation-failed")
            }
            Ok(platform_win::common::desktop::AssociationAdmission::LaunchFailed) | Err(_) => {
                trace_action("desktop:association-launch-failed")
            }
        }
    }
}

fn recycle_desktop_item(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    stable_id: &str,
) -> bool {
    delete_desktop_item(runtime, operations, stable_id, false)
}

fn permanently_delete_desktop_item(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    stable_id: &str,
) -> bool {
    delete_desktop_item(runtime, operations, stable_id, true)
}

fn delete_desktop_item(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    stable_id: &str,
    permanent: bool,
) -> bool {
    let (source, display_name, roots) = {
        let runtime = runtime.borrow();
        let Some(item) = runtime.items.get(stable_id) else {
            trace_action("desktop:delete-stale");
            return false;
        };
        (
            PathBuf::from(&item.activation_token),
            item.display_name.clone(),
            runtime.allowed_roots.clone(),
        )
    };
    if permanent
        && !platform_win::common::desktop_operations::confirm_permanent_delete(&display_name)
    {
        trace_action("desktop:permanent-delete-cancelled");
        return false;
    }
    let request = match operations.borrow_mut().plan(DesktopOperation::Delete {
        source,
        policy: if permanent {
            DeletePolicy::PermanentExplicit
        } else {
            DeletePolicy::Recycle
        },
    }) {
        Ok(request) => request,
        Err(_) => {
            trace_action("desktop:delete-plan-rejected");
            return false;
        }
    };
    let terminal = execute_desktop_operation(&request, &roots, |_, _| true);
    let accepted = operations
        .borrow_mut()
        .terminal(request.correlation_id, terminal)
        .is_ok();
    let succeeded = accepted && terminal == DesktopOperationTerminal::Succeeded;
    trace_action(if succeeded && permanent {
        "desktop:permanent-delete-succeeded"
    } else if succeeded {
        "desktop:recycle-succeeded"
    } else {
        "desktop:delete-failed"
    });
    succeeded
}

fn rename_desktop_item(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    stable_id: &str,
    new_name: &str,
) -> bool {
    let (source, roots) = {
        let runtime = runtime.borrow();
        let Some(item) = runtime.items.get(stable_id) else {
            trace_action("desktop:rename-stale");
            return false;
        };
        (
            PathBuf::from(&item.activation_token),
            runtime.allowed_roots.clone(),
        )
    };
    let request = match operations.borrow_mut().plan(DesktopOperation::Rename {
        source,
        new_name: new_name.to_owned(),
    }) {
        Ok(request) => request,
        Err(_) => {
            trace_action("desktop:rename-plan-rejected");
            return false;
        }
    };
    let terminal = execute_desktop_operation(&request, &roots, |_, _| true);
    let accepted = operations
        .borrow_mut()
        .terminal(request.correlation_id, terminal)
        .is_ok();
    let succeeded = accepted && terminal == DesktopOperationTerminal::Succeeded;
    trace_action(if succeeded {
        "desktop:rename-succeeded"
    } else {
        "desktop:rename-failed"
    });
    succeeded
}

fn transfer_desktop_item(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    transfers: &ProductionTransferRuntime,
    source_id: &str,
    destination_id: &str,
) -> bool {
    let (source_item, destination_item, roots) = {
        let runtime = runtime.borrow();
        let Some(source) = runtime.items.get(source_id).cloned() else {
            trace_action("desktop:transfer-source-stale");
            return false;
        };
        let Some(destination) = runtime.items.get(destination_id).cloned() else {
            trace_action("desktop:transfer-destination-stale");
            return false;
        };
        (source, destination, runtime.allowed_roots.clone())
    };
    if !destination_item.capabilities.folder {
        trace_action("desktop:transfer-destination-not-folder");
        return false;
    }
    let source = PathBuf::from(&source_item.activation_token);
    let destination_directory = PathBuf::from(&destination_item.activation_token);
    let Some(file_name) = source.file_name().map(std::ffi::OsStr::to_os_string) else {
        return false;
    };
    let intent = if source_item.origin == destination_item.origin {
        TransferIntent::Move
    } else {
        TransferIntent::Copy
    };
    let request = match operations.borrow_mut().plan(DesktopOperation::Transfer {
        source,
        destination: destination_directory.join(file_name),
        intent,
        collision: platform_win::common::desktop_operations::CollisionPolicy::Rename,
    }) {
        Ok(request) => request,
        Err(_) => {
            trace_action("desktop:transfer-plan-rejected");
            return false;
        }
    };
    let label = format!("Transferring {}", source_item.display_name);
    let accepted = transfers.start(vec![(request, roots, label)]);
    trace_action(if accepted {
        "desktop:transfer-started"
    } else {
        "desktop:transfer-busy-or-failed"
    });
    accepted
}

fn import_external_desktop_items(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    operations: &Rc<RefCell<DesktopOperationController>>,
    transfers: &ProductionTransferRuntime,
    paths: &[PathBuf],
) -> bool {
    if paths.is_empty() {
        return false;
    }
    let (user_root, desktop_roots) = {
        let runtime = runtime.borrow();
        let Some(user_root) = runtime.user_root.clone() else {
            return false;
        };
        (user_root, runtime.allowed_roots.clone())
    };
    let mut requests = Vec::new();
    for source in paths {
        let Some(name) = source.file_name() else {
            continue;
        };
        let Some(parent) = source.parent() else {
            continue;
        };
        let mut admitted_roots = desktop_roots.clone();
        admitted_roots.push(parent.to_path_buf());
        let request = match operations.borrow_mut().plan(DesktopOperation::Transfer {
            source: source.clone(),
            destination: user_root.join(name),
            intent: TransferIntent::Copy,
            collision: platform_win::common::desktop_operations::CollisionPolicy::Rename,
        }) {
            Ok(request) => request,
            Err(_) => {
                continue;
            }
        };
        requests.push((
            request,
            admitted_roots,
            format!("Copying {}", name.to_string_lossy()),
        ));
    }
    let accepted = transfers.start(requests);
    trace_action(if accepted {
        "desktop:external-drop-started"
    } else {
        "desktop:external-drop-busy-or-rejected"
    });
    accepted
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn provider_request(payload: ProviderRequest, deadline_ms: u64) -> Envelope<ProviderRequest> {
    let sequence = NEXT_PROVIDER_REQUEST.fetch_add(1, Ordering::Relaxed);
    Envelope {
        protocol: CURRENT_PROTOCOL,
        request_id: format!("surface-{sequence}"),
        correlation_id: format!("surface-correlation-{sequence}"),
        deadline_unix_ms: Some(unix_time_ms().saturating_add(deadline_ms)),
        payload,
    }
}

fn query_jump_list(
    provider: &Rc<RefCell<ProviderClient>>,
    application_id: &str,
    local: Vec<CommandDescriptor>,
) -> JumpListModel {
    let request = provider_request(
        ProviderRequest::JumpList(JumpListRequest {
            application_id: application_id.into(),
        }),
        2_000,
    );
    let response = provider
        .borrow_mut()
        .request(&request, Duration::from_millis(500))
        .ok()
        .and_then(|response| {
            (response.terminal == TerminalKind::Success)
                .then_some(response.body)
                .and_then(|body| match body {
                    ResponseBody::JumpList(list) => Some(list),
                    _ => None,
                })
        })
        .unwrap_or_default();
    JumpListModel::compose(response.recent, response.frequent, response.tasks, local)
}

fn taskbar_local_commands(
    pinned: bool,
    target_minimized: Option<bool>,
    application_window_count: usize,
) -> Vec<CommandDescriptor> {
    if pinned && application_window_count == 0 {
        return vec![
            CommandDescriptor {
                id: CommandId("local:taskbar-open".into()),
                label: "Open".into(),
                enabled: true,
                risk: CommandRisk::Normal,
                children: Vec::new(),
            },
            CommandDescriptor {
                id: CommandId("local:taskbar-pin".into()),
                label: "Unpin from taskbar".into(),
                enabled: true,
                risk: CommandRisk::Normal,
                children: Vec::new(),
            },
        ];
    }
    let mut commands = vec![
        CommandDescriptor {
            id: CommandId("local:taskbar-minimize".into()),
            label: "Minimize".into(),
            enabled: target_minimized.is_some_and(|minimized| !minimized),
            risk: CommandRisk::Normal,
            children: Vec::new(),
        },
        CommandDescriptor {
            id: CommandId("local:taskbar-maximize".into()),
            label: "Maximize".into(),
            enabled: target_minimized.is_some(),
            risk: CommandRisk::Normal,
            children: Vec::new(),
        },
        CommandDescriptor {
            id: CommandId("local:taskbar-pin".into()),
            label: if pinned {
                "Unpin from taskbar"
            } else {
                "Pin to taskbar"
            }
            .into(),
            enabled: true,
            risk: CommandRisk::Normal,
            children: Vec::new(),
        },
    ];
    let grouped = application_window_count > 1;
    commands.push(CommandDescriptor {
        id: CommandId(
            if grouped {
                "local:taskbar-close-all"
            } else {
                "local:taskbar-close-window"
            }
            .into(),
        ),
        label: if grouped {
            "Close all windows"
        } else {
            "Close window"
        }
        .into(),
        enabled: application_window_count > 0,
        risk: CommandRisk::Destructive,
        children: Vec::new(),
    });
    commands
}

fn activate_jump_command(command: &CommandDescriptor) -> bool {
    let id = command.id.0.as_str();
    let path = id
        .strip_prefix("jump:open:")
        .or_else(|| id.strip_prefix("jump:launch:"));
    path.is_some_and(|path| {
        platform_win::common::desktop::launch_association(Path::new(path)).is_ok()
    })
}

fn send_notification_event(
    client: &Rc<RefCell<NotificationClient>>,
    key: &IconKey,
    kind: NotificationEventKind,
) {
    if kind != NotificationEventKind::Hover {
        allow_foreground_handoff();
    }
    let sequence = NEXT_PROVIDER_REQUEST.fetch_add(1, Ordering::Relaxed);
    let request = NotificationMutation::Event {
        event: NotificationEvent {
            correlation_id: format!("notification-event-{sequence}"),
            key: key.clone(),
            kind,
            admitted_unix_ms: unix_time_ms(),
        },
    };
    let completed = client
        .borrow_mut()
        .request(&request, Duration::from_millis(100))
        .is_ok_and(|response| {
            matches!(
                response,
                NotificationHostResponse::Accepted { changed: false, .. }
            )
        });
    trace_action(if completed {
        "notification:event-completed"
    } else {
        "notification:event-rejected"
    });
}

fn activate_start_command(command: &CommandDescriptor, executor: &gpui::BackgroundExecutor) {
    let id = command.id.0.as_str();
    if let Some(aumid) = id.strip_prefix("packaged:") {
        let aumid = aumid.to_owned();
        executor.spawn(async move {
            let launched = platform_win::common::start_search::activate_packaged_application(&aumid);
            trace_action(if launched { "start:activation-succeeded" } else { "start:activation-rejected" });
        }).detach();
        return;
    }
    if let Some(path) = id.strip_prefix("folder:") {
        let path = PathBuf::from(path);
        executor.spawn(async move {
            launch_superexplorer_at(Some(&path));
        }).detach();
        return;
    }
    if let Some(path) = id.strip_prefix("reveal:") {
        let path = PathBuf::from(path);
        executor.spawn(async move {
            launch_superexplorer_with(|resolved| {
                explorer_bridge::build_reveal_launch(resolved, &path)
            });
        })
        .detach();
        return;
    }
    let outcome = if let Some(uri) = id.strip_prefix("settings:") {
        platform_win::common::desktop::launch_settings_uri(uri).is_ok()
    } else if let Some(path) = id.strip_prefix("open:") {
        matches!(
            platform_win::common::desktop::launch_association(Path::new(path)),
            Ok(platform_win::common::desktop::AssociationAdmission::Launched)
        )
    } else {
        false
    };
    trace_action(if outcome {
        "start:activation-succeeded"
    } else {
        "start:activation-rejected"
    });
}

fn local_context_menu(stable_id: &str) -> Option<MenuModel> {
    let catalog = live_desktop_catalog();
    let command = |id: &str, key: &str, risk| CommandDescriptor {
        id: CommandId(format!("local:{id}")),
        label: catalog.t(key),
        enabled: true,
        risk,
        children: Vec::new(),
    };
    let commands = if stable_id == "desktop-background" {
        vec![
            command("refresh", "desktop-menu-refresh", CommandRisk::Normal),
            command("sort-name", "desktop-menu-sort-name", CommandRisk::Normal),
            command("sort-kind", "desktop-menu-sort-kind", CommandRisk::Normal),
            command("sort-size", "desktop-menu-sort-size", CommandRisk::Normal),
            command("sort-modified", "desktop-menu-sort-modified", CommandRisk::Normal),
            command("sort-ascending", "desktop-menu-sort-ascending", CommandRisk::Normal),
            command("sort-descending", "desktop-menu-sort-descending", CommandRisk::Normal),
            command("new", "desktop-menu-new-folder", CommandRisk::Normal),
        ]
    } else {
        vec![
            command("open", "desktop-menu-open", CommandRisk::Normal),
            command("rename", "desktop-menu-rename", CommandRisk::Normal),
            command("recycle", "desktop-menu-delete", CommandRisk::Destructive),
            command("properties", "desktop-menu-properties", CommandRisk::Normal),
        ]
    };
    MenuModel::new(MenuEnumeration {
        generation: 0,
        selection_fingerprint: stable_id.into(),
        commands,
        optional_enrichment_complete: false,
    })
    .ok()
}

fn enumerate_desktop_context_menu(
    runtime: &Rc<RefCell<DesktopNamespaceRuntime>>,
    provider: &Rc<RefCell<ProviderClient>>,
    stable_id: &str,
) -> Option<MenuModel> {
    let background = stable_id == "desktop-background";
    if !background && !runtime.borrow().items.contains_key(stable_id) {
        return None;
    }
    if background {
        return local_context_menu(stable_id);
    }
    let request = provider_request(
        ProviderRequest::ContextMenuEnumerate(MenuContext {
            selection_fingerprint: stable_id.into(),
            selection_count: usize::from(!background),
            background,
            can_open: !background,
            can_rename: !background,
            can_delete: !background,
            can_show_properties: !background,
        }),
        2_000,
    );
    let menu = provider
        .borrow_mut()
        .request(&request, Duration::from_millis(200))
        .ok()
        .and_then(|response| {
            (response.terminal == TerminalKind::Success)
                .then_some(response.body)
                .and_then(|body| match body {
                    ResponseBody::Menu(menu) => MenuModel::new(menu).ok(),
                    _ => None,
                })
        });
    if menu.is_some() {
        trace_action("desktop:context-menu-provider");
        menu
    } else {
        trace_action("desktop:context-menu-fallback");
        local_context_menu(stable_id)
    }
}

fn invoke_desktop_context_menu(
    provider: &Rc<RefCell<ProviderClient>>,
    invocation: &MenuInvocation,
) -> Option<String> {
    if let Some(command) = invocation.token.strip_prefix("local:") {
        return matches!(
            command,
            "open"
                | "rename"
                | "recycle"
                | "properties"
                | "refresh"
                | "sort-name"
                | "sort-kind"
                | "sort-size"
                | "sort-modified"
                | "sort-ascending"
                | "sort-descending"
                | "new"
        )
        .then(|| command.to_owned());
    }
    let request = provider_request(
        ProviderRequest::ContextMenuInvoke(invocation.clone()),
        2_000,
    );
    provider
        .borrow_mut()
        .request(&request, Duration::from_secs(2))
        .ok()
        .and_then(|response| {
            (response.terminal == TerminalKind::Success)
                .then_some(response.body)
                .and_then(|body| match body {
                    ResponseBody::MenuInvocation(result) => Some(result.command_id),
                    _ => None,
                })
        })
}

fn create_desktop_folder(runtime: &Rc<RefCell<DesktopNamespaceRuntime>>) -> bool {
    let (Some(user_root), allowed_roots) = ({
        let runtime = runtime.borrow();
        (runtime.user_root.clone(), runtime.allowed_roots.clone())
    }) else {
        trace_action("desktop:new-folder-root-unavailable");
        return false;
    };
    let created = platform_win::common::desktop_operations::create_directory(
        &user_root,
        &live_desktop_catalog().t("desktop-new-folder-name"),
        &allowed_roots,
    )
    .is_ok();
    trace_action(if created {
        "desktop:new-folder-created"
    } else {
        "desktop:new-folder-failed"
    });
    created
}

fn show_desktop_item_properties(runtime: &Rc<RefCell<DesktopNamespaceRuntime>>, stable_id: &str) {
    let path = runtime
        .borrow()
        .items
        .get(stable_id)
        .map(|item| PathBuf::from(&item.activation_token));
    if path
        .as_deref()
        .is_some_and(|path| platform_win::common::desktop::show_properties(path).is_ok())
    {
        trace_action("desktop:properties-opened");
    } else {
        trace_action("desktop:properties-failed");
    }
}

fn reconcile_minimized_window_shelf(
    shelf: &Rc<RefCell<MinimizedWindowShelf>>,
    windows: &[OwnedTaskWindow],
) {
    let report = shelf.borrow_mut().reconcile(windows);
    for window_identity in report.newly_shelved {
        trace_action(&format!("task:minimized-shelved:{window_identity}"));
    }
    for (window_identity, error) in report.failures {
        report_error(
            "task:minimized-shelf",
            format!("{window_identity}: {error}"),
        );
    }
}

fn reconcile_minimized_window_shelf_snapshot(shelf: &Rc<RefCell<MinimizedWindowShelf>>) {
    // Explorer already keeps minimized windows off the desktop.
    if explorer_taskbar_present() {
        return;
    }
    match snapshot_task_windows() {
        Ok(windows) => reconcile_minimized_window_shelf(shelf, &windows),
        Err(error) => report_error("task:minimized-shelf-snapshot", error),
    }
}

fn activate_task(
    stable_id: &str,
    minimized_window_shelf: &Rc<RefCell<MinimizedWindowShelf>>,
) {
    use platform_win::common::taskbar::{TaskPrimaryOutcome, activate_taskbar_window};

    trace_action("task");
    trace_action(&format!("task:identity:{stable_id}"));
    let trace = match activate_taskbar_window(stable_id) {
        Ok(TaskPrimaryOutcome::Minimized) => {
            reconcile_minimized_window_shelf_snapshot(minimized_window_shelf);
            "task:left-minimized"
        }
        Ok(TaskPrimaryOutcome::Activated) => "task:left-activated",
        Ok(TaskPrimaryOutcome::RestoredAndActivated) => "task:left-restored-activated",
        Err(reason) if reason == "task-window-foreground-denied" => "task:left-foreground-denied",
        Err(_) => "task:left-action-rejected",
    };
    trace_action(trace);
}

fn pinned_application(stable_id: &str) -> Option<&str> {
    let application = stable_id.strip_prefix(PINNED_TASK_PREFIX)?;
    platform_win::common::desktop::is_desktop_executable_path(Path::new(application))
        .then_some(application)
}

fn set_taskbar_application_pin(
    store: &mut settings_store::SettingsStore<platform_win::common::settings_file::NativeSettingsFileSystem>,
    target: &Path,
    current: &mut settings_store::SettingsV1,
    executable: &str,
    pinned: bool,
) -> bool {
    let already_pinned = current.taskbar.pins.iter().any(|path| path.eq_ignore_ascii_case(executable));
    if already_pinned == pinned {
        return true;
    }
    let mut next = current.clone();
    if pinned {
        if !platform_win::common::desktop::is_desktop_executable_path(Path::new(executable)) {
            return false;
        }
        next.taskbar.pins.push(executable.into());
    } else {
        next.taskbar.pins.retain(|path| !path.eq_ignore_ascii_case(executable));
    }
    match store.save(target, &next) {
        Ok(saved) => {
            *current = saved;
            platform_win::common::taskbar::request_taskbar_refresh();
            true
        }
        Err(_) => false,
    }
}

/// Puts `source` right before `target`, or right after it. Returns false when it already is
/// there, so asking twice for the same place changes nothing.
fn place_taskbar_item(items: &mut [String], source: &str, target: &str, after: bool) -> bool {
    let Some(from) = items.iter().position(|item| item.eq_ignore_ascii_case(source)) else {
        return false;
    };
    let Some(target) = items.iter().position(|item| item.eq_ignore_ascii_case(target)) else {
        return false;
    };
    if from == target {
        return false;
    }
    // The place counts the items that stay in front of the moved one.
    let to = if from < target {
        target - usize::from(!after)
    } else {
        target + usize::from(after)
    };
    match from.cmp(&to) {
        std::cmp::Ordering::Less => items[from..=to].rotate_left(1),
        std::cmp::Ordering::Greater => items[to..=from].rotate_right(1),
        std::cmp::Ordering::Equal => return false,
    }
    true
}

fn open_pinned_application(application: &str, executor: &gpui::BackgroundExecutor) {
    use platform_win::common::{
        desktop::{AssociationAdmission, launch_desktop_application},
        taskbar::{WindowAction, apply_switchable_window_action},
    };

    let application = application.to_owned();
    executor.spawn(async move {
        let existing = enumerate_task_windows().ok().and_then(|windows| {
            windows.into_iter().find(|window| {
                window.is_switchable() && window.application_identity.eq_ignore_ascii_case(&application)
            })
        });
        let trace = if let Some(window) = existing {
            if apply_switchable_window_action(&window.window_identity, WindowAction::RestoreAndActivate).is_ok() {
                "task-pin:activated"
            } else {
                "task-pin:activation-rejected"
            }
        } else if matches!(launch_desktop_application(Path::new(&application)), Ok(AssociationAdmission::Launched)) {
            "task-pin:launched"
        } else {
            "task-pin:launch-rejected"
        };
        trace_action(trace);
    }).detach();
}

#[cfg(windows)]
fn open_dropped_task_paths(executable: &Path, paths: &[PathBuf]) {
    use platform_win::common::desktop::{
        AssociationAdmission, is_taskbar_file_manager, launch_desktop_application_with_paths,
    };

    if is_taskbar_file_manager(executable) {
        for path in paths.iter().filter(|path| path.is_absolute() && path.is_dir()) {
            launch_superexplorer_at(Some(path));
        }
        return;
    }
    let launched = matches!(
        launch_desktop_application_with_paths(executable, paths),
        Ok(AssociationAdmission::Launched)
    );
    trace_action(if launched {
        "task:file-drop-launched"
    } else {
        "task:file-drop-launch-rejected"
    });
}

fn show_desktop_observation(
    window: platform_win::common::taskbar::OwnedTaskWindow,
) -> ShowDesktopObservation {
    ShowDesktopObservation {
        target: ShowDesktopTarget {
            hwnd_identity: window.hwnd_identity,
            process_id: window.process_id,
            window_identity: window.window_identity,
        },
        visible: window.visible,
        tool_window: window.tool_window,
        cloaked: window.cloaked,
        owned_transient: window.owned_transient,
        minimized: window.minimized,
    }
}

fn run_show_desktop_cycle(
    session: &Rc<RefCell<ShowDesktopSession>>,
    minimized_window_shelf: &Rc<RefCell<MinimizedWindowShelf>>,
) {
    let Ok(windows) = snapshot_task_windows() else {
        trace_action("show-desktop:snapshot-rejected");
        return;
    };
    let windows = minimized_window_shelf.borrow().task_windows(windows);
    let snapshot = windows
        .into_iter()
        .map(show_desktop_observation)
        .collect::<Vec<_>>();
    let plan = session.borrow().plan(&snapshot);
    match plan {
        ShowDesktopPlan::Minimize(targets) => {
            let succeeded = targets
                .into_iter()
                .filter(|target| {
                    platform_win::common::taskbar::apply_window_action_to_owned_identity(
                        target.hwnd_identity,
                        target.process_id,
                        &target.window_identity,
                        platform_win::common::taskbar::WindowAction::Minimize,
                    )
                    .is_ok()
                })
                .collect::<Vec<_>>();
            let active = !succeeded.is_empty();
            if active {
                reconcile_minimized_window_shelf_snapshot(minimized_window_shelf);
            }
            session.borrow_mut().complete_minimize(succeeded);
            trace_action(if active {
                "show-desktop:minimized"
            } else {
                "show-desktop:no-targets"
            });
        }
        ShowDesktopPlan::Restore(targets) => {
            for target in targets {
                minimized_window_shelf
                    .borrow_mut()
                    .begin_restore(&target.window_identity);
                if let Err(error) =
                    platform_win::common::taskbar::apply_window_action_to_owned_identity(
                        target.hwnd_identity,
                        target.process_id,
                        &target.window_identity,
                        platform_win::common::taskbar::WindowAction::Restore,
                    )
                {
                    report_error("show-desktop:restore", error);
                }
            }
            session.borrow_mut().complete_restore();
            trace_action("show-desktop:restored");
        }
    }
}

fn apply_taskbar_context_setting(
    settings: &mut TaskbarSettings,
    command: TaskbarContextCommand,
) -> bool {
    match command {
        TaskbarContextCommand::CycleSearchMode => {
            settings.search_mode = match settings.search_mode {
                TaskbarSearchMode::Hidden => TaskbarSearchMode::Icon,
                TaskbarSearchMode::Icon => TaskbarSearchMode::Box,
                TaskbarSearchMode::Box => TaskbarSearchMode::Hidden,
            };
            true
        }
        TaskbarContextCommand::ToggleTaskView => {
            settings.show_task_view = !settings.show_task_view;
            true
        }
        TaskbarContextCommand::ToggleLockTaskbar => {
            settings.locked = !settings.locked;
            true
        }
        _ => false,
    }
}

fn task_hwnd(stable_id: &str) -> Option<isize> {
    let hex = stable_id.rsplit(':').next()?;
    usize::from_str_radix(hex, 16)
        .ok()
        .map(|value| value as isize)
}

fn apply_flyout_action(action: FlyoutAction) {
    use platform_win::common::taskbar::{WindowAction, apply_switchable_window_action};

    let (window_id, action) = match action {
        FlyoutAction::Activate(window_id) => (window_id, WindowAction::RestoreAndActivate),
        FlyoutAction::Close(window_id) => (window_id, WindowAction::Close),
    };
    trace_action(&format!("task-flyout:identity:{}", window_id.as_str()));
    let trace = match apply_switchable_window_action(window_id.as_str(), action) {
        Ok(()) => "task-flyout:action-succeeded",
        Err(reason) if reason == "task-window-foreground-denied" => "task-flyout:foreground-denied",
        Err(_) => "task-flyout:action-rejected",
    };
    trace_action(trace);
}

fn apply_task_view_effect(effect: TaskViewEffect) -> bool {
    let TaskViewEffect::MoveWindow {
        window_id,
        desktop_id,
    } = effect
    else {
        trace_action("task-view:unsupported-effect-rejected");
        return false;
    };
    let completed = snapshot_task_windows()
        .ok()
        .and_then(|windows| {
            windows.into_iter().find(|window| {
                window.window_identity == window_id.as_str()
                    && !window.tool_window
                    && !window.owned_transient
            })
        })
        .is_some_and(|window| {
            let hwnd = window.hwnd_identity;
            platform_win::common::virtual_desktop::move_window_to_desktop(hwnd, false, desktop_id)
                .is_ok()
                && platform_win::common::virtual_desktop::window_desktop_id(hwnd, false)
                    .is_ok_and(|observed| observed == desktop_id)
        });
    trace_action(if completed {
        "task-view:move-succeeded"
    } else {
        "task-view:move-rejected"
    });
    completed
}

fn group_window_ids(stable_id: &str) -> Vec<isize> {
    stable_id
        .strip_prefix("task-group:")
        .into_iter()
        .flat_map(|ids| ids.split(','))
        .filter_map(|value| usize::from_str_radix(value, 16).ok())
        .map(|value| value as isize)
        .collect()
}

struct OpenTaskPreview {
    stable_id: String,
    handle: gpui::WindowHandle<TaskFlyoutView>,
}

type TaskFlyoutSlot = Rc<RefCell<Option<OpenTaskPreview>>>;
type AltTabSlot = Rc<RefCell<Option<gpui::WindowHandle<AltTabView>>>>;

fn preview_card_width_for_size(width: i32, height: i32, maximum_width: f32) -> u16 {
    if width <= 0 || height <= 0 || maximum_width <= 0.0 {
        return 1;
    }
    ((width as f32 / height as f32) * 188.0 + 16.0)
        .round()
        .clamp(160.0_f32.min(maximum_width), maximum_width) as u16
}

fn preview_cards(
    stable_id: &str,
    previews_enabled: bool,
    monitor: &MonitorRecord,
) -> Vec<PreviewCard> {
    let group = group_window_ids(stable_id);
    let is_group = !group.is_empty();
    let selected = if !is_group {
        task_hwnd(stable_id).into_iter().collect::<Vec<_>>()
    } else {
        group
    };
    let selected = selected.into_iter().take(4).collect::<Vec<_>>();
    let card_count = selected.len().max(1);
    let scale = monitor.dpi_x as f32 / 96.0;
    let available_width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale - 16.0;
    let gaps = 8.0 * card_count.saturating_sub(1) as f32;
    let maximum_card_width = ((available_width - gaps) / card_count as f32)
        .floor()
        .clamp(1.0, 420.0);
    let Ok(windows) = snapshot_task_windows() else {
        return Vec::new();
    };
    let now = unix_time_ms();
    windows
        .into_iter()
        .filter(|window| {
            window.is_switchable()
                && selected.contains(&window.hwnd_identity)
                && (is_group || window.window_identity == stable_id)
        })
        .take(4)
        .filter_map(|window| {
            let window_id = shell_core::WindowId::new(window.window_identity).ok()?;
            let preview_available = previews_enabled
                && matches!(
                    platform_win::common::taskbar_preview::admit_live_preview(
                        window.hwnd_identity,
                        false,
                        now,
                        unix_time_ms(),
                    ),
                    platform_win::common::taskbar_preview::PreviewAdmission::Available { .. }
                );
            let preview_width =
                platform_win::common::taskbar_preview::source_client_size(window.hwnd_identity)
                    .map(|(width, height)| {
                        preview_card_width_for_size(width, height, maximum_card_width)
                    })
                    .unwrap_or_else(|_| preview_card_width_for_size(1, 1, maximum_card_width));
            Some(PreviewCard {
                window_id,
                title: if window.title.is_empty() {
                    window.application_identity
                } else {
                    window.title
                },
                minimized: window.minimized,
                preview_available,
                preview_source: preview_available.then_some(window.hwnd_identity),
                preview_width,
            })
        })
        .collect()
}

fn alt_tab_windows(mut windows: Vec<OwnedTaskWindow>, shell_pid: u32) -> Vec<OwnedTaskWindow> {
    windows.retain(|window| window.process_id != shell_pid && window.is_switchable());
    if let Some(foreground) = windows.iter().position(|window| window.foreground) {
        windows[..=foreground].rotate_right(1);
    }
    windows
}

fn alt_tab_cards() -> (Vec<PreviewCard>, bool) {
    let windows = alt_tab_windows(enumerate_task_windows().unwrap_or_default(), std::process::id());
    let has_foreground = windows.first().is_some_and(|window| window.foreground);
    let now = unix_time_ms();
    let cards = windows
        .into_iter()
        .filter_map(|window| {
            let window_id = shell_core::WindowId::new(window.window_identity).ok()?;
            let preview_available = matches!(
                platform_win::common::taskbar_preview::admit_live_preview(
                    window.hwnd_identity,
                    false,
                    now,
                    unix_time_ms(),
                ),
                platform_win::common::taskbar_preview::PreviewAdmission::Available { .. }
            );
            Some(PreviewCard {
                window_id,
                title: if window.title.is_empty() {
                    window.application_identity
                } else {
                    window.title
                },
                minimized: window.minimized,
                preview_available,
                preview_source: preview_available.then_some(window.hwnd_identity),
                preview_width: 220,
            })
        })
        .collect();
    (cards, has_foreground)
}

fn primary_taskbar_monitor(monitors: &[MonitorRecord]) -> Option<&MonitorRecord> {
    monitors.iter().find(|monitor| monitor.primary).or_else(|| monitors.first())
}

fn alt_tab_options(monitor: &MonitorRecord, card_count: usize) -> WindowOptions {
    let scale = monitor.dpi_x as f32 / 96.0;
    let work_left = monitor.work_area.left as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let work_width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale;
    let work_height = (monitor.work_area.bottom - monitor.work_area.top) as f32 / scale;
    let columns = card_count.clamp(1, 4);
    let rows = card_count.max(1).div_ceil(columns).min(3);
    let width = (columns as f32 * 228.0 + 16.0).min((work_width - 16.0).max(1.0));
    let height = (rows as f32 * 178.0 + 16.0).min((work_height - 16.0).max(1.0));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(
                px(work_left + (work_width - width) / 2.0),
                px(work_top + (work_height - height) / 2.0),
            ),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn open_or_cycle_alt_tab(app: &mut App, slot: &AltTabSlot, monitor: &MonitorRecord, delta: i32) {
    if let Some(handle) = *slot.borrow()
        && handle
            .update(app, |view, _, cx| view.cycle(delta, cx))
            .is_ok()
    {
        return;
    }
    slot.borrow_mut().take();
    let (cards, has_foreground) = alt_tab_cards();
    if cards.is_empty() {
        return;
    }
    let dismiss_slot = Rc::clone(slot);
    let opened = app.open_window(
        alt_tab_options(monitor, cards.len().min(12)),
        move |window, cx| {
            let destination_hwnd = hwnd(window).unwrap_or_default();
            if promote_owned_popup_topmost(destination_hwnd).is_err() {
                window.remove_window();
            }
            cx.new(|_| {
                AltTabView::new(
                    cards,
                    delta,
                    has_foreground,
                    Rc::new(apply_flyout_action),
                    Rc::new(move |window, _| {
                        window.remove_window();
                        *dismiss_slot.borrow_mut() = None;
                    }),
                    destination_hwnd,
                )
            })
        },
    );
    if let Ok(handle) = opened {
        *slot.borrow_mut() = Some(handle);
        trace_action("alt-tab:opened");
    }
}

fn close_alt_tab(app: &mut App, slot: &AltTabSlot, commit: bool) {
    let Some(handle) = slot.borrow_mut().take() else {
        return;
    };
    let action = handle
        .update(app, |view, window, _| {
            let action = commit.then(|| view.selected_action()).flatten();
            window.remove_window();
            action
        })
        .ok()
        .flatten();
    if let Some(action) = action {
        apply_flyout_action(action);
        trace_action("alt-tab:committed");
    } else {
        trace_action("alt-tab:cancelled");
    }
}

fn schedule_preview_close(
    app: &mut App,
    controller: Rc<RefCell<HoverPreviewController>>,
    slot: TaskFlyoutSlot,
    active_popup: Rc<Cell<isize>>,
    token: u64,
) {
    let background = app.background_executor().clone();
    let foreground = app.foreground_executor().clone();
    let async_app = app.to_async();
    foreground
        .spawn(async move {
            background
                .timer(Duration::from_millis(HOVER_PREVIEW_CLOSE_GRACE_MS))
                .await;
            if let Err(error) = async_app.try_update(|app| {
                if controller.borrow().can_close(token)
                    && let Some(preview) = slot.borrow_mut().take()
                {
                    let _ = preview.handle.update(app, |_, window, _| window.remove_window());
                    active_popup.set(0);
                    trace_action("task-preview:hover-closed");
                }
            }) {
                report_error("task-preview:close-update", error);
            }
        })
        .detach();
}

fn schedule_preview_pointer_monitor(
    app: &mut App,
    slot: TaskFlyoutSlot,
    active_popup: Rc<Cell<isize>>,
    taskbar_hwnd: isize,
    popup_hwnd: isize,
) {
    let background = app.background_executor().clone();
    let foreground = app.foreground_executor().clone();
    let async_app = app.to_async();
    foreground
        .spawn(async move {
            let mut outside_since = None::<Instant>;
            loop {
                background.timer(Duration::from_millis(50)).await;
                if active_popup.get() != popup_hwnd {
                    return;
                }
                let cursor_root = platform_win::common::taskbar::cursor_root_window().unwrap_or(0);
                if cursor_root == taskbar_hwnd || cursor_root == popup_hwnd {
                    outside_since = None;
                    continue;
                }
                let start = *outside_since.get_or_insert_with(Instant::now);
                if start.elapsed() < Duration::from_millis(HOVER_PREVIEW_CLOSE_GRACE_MS) {
                    continue;
                }
                if let Err(error) = async_app.try_update(|app| {
                    if active_popup.get() == popup_hwnd {
                        if let Some(preview) = slot.borrow_mut().take() {
                            let _ = preview.handle.update(app, |_, window, _| window.remove_window());
                        }
                        active_popup.set(0);
                        trace_action("task-preview:hover-closed");
                    }
                }) {
                    report_error("task-preview:pointer-monitor-update", error);
                }
                return;
            }
        })
        .detach();
}

fn open_task_preview(
    stable_id: &str,
    app: &mut App,
    slot: &TaskFlyoutSlot,
    monitor: &MonitorRecord,
    previews_enabled: bool,
    controller: Rc<RefCell<HoverPreviewController>>,
    taskbar_hwnd: isize,
    active_popup: Rc<Cell<isize>>,
    owned_shell: bool,
    taskbar_rows: u8,
    edge: TaskbarEdge,
    source: PreviewOpenSource,
) {
    let cards = preview_cards(stable_id, previews_enabled, monitor);
    if cards.is_empty() {
        return;
    }
    if let Some(existing) = slot.borrow_mut().take() {
        let _ = existing.handle.update(app, |_, window, _| window.remove_window());
    }
    let dismiss_slot = Rc::clone(slot);
    let hover_slot = Rc::clone(slot);
    let hover_controller = Rc::clone(&controller);
    let popup_identity = Rc::clone(&active_popup);
    let monitor_slot = Rc::clone(slot);
    let topmost_established = Rc::new(Cell::new(false));
    let topmost_for_open = Rc::clone(&topmost_established);
    let anchor_physical_x = physical_cursor_position().ok().map(|(x, _)| x);
    let opened = app.open_window(
        options_at_taskbar_edge(monitor, edge, |monitor| task_flyout_options(
            monitor,
            &cards,
            anchor_physical_x,
            owned_shell,
            taskbar_rows,
            source,
        )),
        move |window, cx| {
            if source.activates_window() {
                window.activate_window();
            }
            let destination_hwnd = hwnd(window).unwrap_or_default();
            if promote_owned_popup_topmost(destination_hwnd).is_err() {
                trace_action("task-preview:topmost-rejected");
                window.remove_window();
            } else {
                topmost_for_open.set(true);
                trace_action("task-preview:topmost-established");
                trace_action(&format!("task-preview:surface:{destination_hwnd:X}"));
            }
            let dismiss_slot = Rc::clone(&dismiss_slot);
            let hover_slot = Rc::clone(&hover_slot);
            let hover_controller = Rc::clone(&hover_controller);
            if topmost_for_open.get() {
                popup_identity.set(destination_hwnd);
                schedule_preview_pointer_monitor(
                    cx,
                    Rc::clone(&monitor_slot),
                    Rc::clone(&popup_identity),
                    taskbar_hwnd,
                    destination_hwnd,
                );
            } else {
                popup_identity.set(0);
            }
            let dismiss_popup_identity = Rc::clone(&popup_identity);
            let hover_popup_identity = Rc::clone(&popup_identity);
            cx.new(move |cx| {
                TaskFlyoutView::new(
                    cards,
                    Rc::new(apply_flyout_action),
                    Rc::new(move |window, _| {
                        window.remove_window();
                        *dismiss_slot.borrow_mut() = None;
                        dismiss_popup_identity.set(0);
                    }),
                    Rc::new(move |hovered, app| {
                        let token = if hovered {
                            hover_controller.borrow_mut().enter_popup()
                        } else {
                            hover_controller.borrow_mut().leave_popup()
                        };
                        if !hovered {
                            schedule_preview_close(
                                app,
                                Rc::clone(&hover_controller),
                                Rc::clone(&hover_slot),
                                Rc::clone(&hover_popup_identity),
                                token,
                            );
                        }
                    }),
                    destination_hwnd,
                    source.assigns_keyboard_focus(),
                    cx,
                )
            })
        },
    );
    if let Ok(handle) = opened {
        if topmost_established.get() {
            *slot.borrow_mut() = Some(OpenTaskPreview {
                stable_id: stable_id.to_owned(),
                handle,
            });
            trace_action("task-preview:hover-opened");
        } else {
            let _ = handle.update(app, |_, window, _| window.remove_window());
        }
    }
}

fn schedule_preview_open(
    app: &mut App,
    stable_id: String,
    controller: Rc<RefCell<HoverPreviewController>>,
    slot: TaskFlyoutSlot,
    monitor: MonitorRecord,
    previews_enabled: bool,
    taskbar_hwnd: isize,
    active_popup: Rc<Cell<isize>>,
    owned_shell: bool,
    taskbar_rows: u8,
    top_edge: Arc<AtomicBool>,
    token: u64,
) {
    let background = app.background_executor().clone();
    let foreground = app.foreground_executor().clone();
    let async_app = app.to_async();
    foreground
        .spawn(async move {
            background
                .timer(Duration::from_millis(HOVER_PREVIEW_DELAY_MS))
                .await;
            if let Err(error) = async_app.try_update(|app| {
                if controller.borrow().can_open(&stable_id, token) {
                    open_task_preview(
                        &stable_id,
                        app,
                        &slot,
                        &monitor,
                        previews_enabled,
                        Rc::clone(&controller),
                        taskbar_hwnd,
                        Rc::clone(&active_popup),
                        owned_shell,
                        taskbar_rows,
                        TaskbarEdge::from_top(top_edge.load(Ordering::Acquire)),
                        PreviewOpenSource::Hover,
                    );
                }
            }) {
                report_error("task-preview:open-update", error);
            }
        })
        .detach();
}

fn progress_for_task(
    stable_id: &str,
    states: &BTreeMap<(isize, u32), TaskbarWindowState>,
) -> ProgressState {
    let window_ids = task_window_ids(stable_id);
    let progress = reduce_group_progress(
        states
            .iter()
            .filter(|((hwnd, _), _)| window_ids.contains(hwnd))
            .map(|(_, state)| state.progress),
    );
    let value = progress.permille().unwrap_or(0);
    match progress.kind {
        TaskbarProgressKind::None => ProgressState::None,
        TaskbarProgressKind::Indeterminate => ProgressState::Indeterminate,
        TaskbarProgressKind::Normal => ProgressState::Normal(value),
        TaskbarProgressKind::Paused => ProgressState::Paused(value),
        TaskbarProgressKind::Error => ProgressState::Error(value),
    }
}

/// Application identities of open windows. They are only read while a badge exists.
#[derive(Default)]
struct WindowApplications(BTreeMap<isize, String>);

impl WindowApplications {
    fn id(&mut self, hwnd: isize) -> Option<&str> {
        if let std::collections::btree_map::Entry::Vacant(entry) = self.0.entry(hwnd) {
            // A new window can set its identity later, so a miss is not remembered.
            entry.insert(platform_win::common::taskbar_badge::window_application_id(hwnd)?);
        }
        self.0.get(&hwnd).map(String::as_str)
    }

    fn retain_tasks(&mut self, tasks: &TaskbarTasks) {
        if self.0.is_empty() {
            return;
        }
        let open = tasks
            .shared
            .iter()
            .chain(tasks.by_monitor.iter().flat_map(|routed| routed.values().flatten()))
            .flat_map(|task| task_window_ids(&task.stable_id))
            .collect::<BTreeSet<_>>();
        self.0.retain(|hwnd, _| open.contains(hwnd));
    }
}

fn task_window_ids(stable_id: &str) -> BTreeSet<isize> {
    task_hwnd(stable_id)
        .into_iter()
        .chain(group_window_ids(stable_id))
        .collect()
}

/// An overlay icon has priority. A combined button shows the one set last.
fn badge_for_task(
    stable_id: &str,
    states: &BTreeMap<(isize, u32), TaskbarWindowState>,
    badges: &[TaskbarApplicationBadge],
    applications: &mut WindowApplications,
) -> Option<TaskBadge> {
    let windows = task_window_ids(stable_id);
    if let Some(overlay) = states
        .iter()
        .filter(|((hwnd, _), _)| windows.contains(hwnd))
        .filter_map(|(_, state)| state.overlay.as_ref())
        .max_by_key(|overlay| overlay.sequence)
    {
        return Some(TaskBadge::Icon {
            images: Arc::new(overlay.images.clone()),
            description: overlay.description.clone(),
        });
    }
    if badges.is_empty() {
        return None;
    }
    windows.into_iter().find_map(|hwnd| {
        let id = applications.id(hwnd)?;
        let badge = badges
            .iter()
            .find(|badge| badge.application_id.eq_ignore_ascii_case(id))?;
        Some(match badge.value {
            TaskbarBadgeValue::Number(count) => TaskBadge::Count(count),
            TaskbarBadgeValue::Glyph(symbol) => TaskBadge::Symbol(symbol),
        })
    })
}

fn task_icon_source_edge(monitors: &[MonitorRecord]) -> u32 {
    let maximum_dpi = monitors
        .iter()
        .flat_map(|monitor| [monitor.dpi_x, monitor.dpi_y])
        .filter(|dpi| *dpi > 0)
        .max()
        .unwrap_or(96)
        .max(96);
    let logical_edge = WindowsGuiMetrics::TASK_ICON_EDGE.ceil() as u64;
    let physical_edge = (logical_edge * u64::from(maximum_dpi)).div_ceil(96);
    u32::try_from(physical_edge)
        .unwrap_or(u32::MAX)
        .clamp(32, 64)
}

#[derive(Default)]
struct TaskbarTasks {
    shared: Vec<AccessibleTask>,
    by_monitor: Option<BTreeMap<String, Vec<AccessibleTask>>>,
}

impl TaskbarTasks {
    fn for_monitor(&self, monitor: &str) -> &[AccessibleTask] {
        match &self.by_monitor {
            Some(tasks) => tasks.get(monitor).map_or(&[], Vec::as_slice),
            None => &self.shared,
        }
    }
}

#[derive(PartialEq, Eq)]
struct TaskbarWindowRouting {
    displays: BTreeSet<String>,
    primary: String,
}

impl TaskbarWindowRouting {
    fn new(monitors: &[MonitorRecord], local: bool) -> Option<Self> {
        if !local || monitors.len() < 2 {
            return None;
        }
        let primary = monitors.iter().find(|monitor| monitor.primary)?.device_name.clone();
        let displays = monitors.iter().map(|monitor| monitor.device_name.clone()).collect();
        Some(Self { displays, primary })
    }
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct TaskIconSource {
    window: Option<(isize, u32)>,
    application: String,
    edge: u32,
}

impl TaskIconSource {
    fn load(&self) -> Option<IconData> {
        use platform_win::common::icon::{plain_shell_icon_for_path, window_icon};

        let path = Path::new(&self.application);
        match self.window {
            Some((hwnd, _)) => window_icon(hwnd, path.is_file().then_some(path), self.edge),
            None => plain_shell_icon_for_path(path, self.edge),
        }
    }
}

type TaskIconBatch = Vec<(TaskIconSource, Option<IconData>)>;

#[derive(Default)]
struct TaskIconCache {
    requested: BTreeSet<TaskIconSource>,
    loaded: BTreeMap<TaskIconSource, Option<IconData>>,
    in_flight: Option<mpsc::Receiver<TaskIconBatch>>,
    /// Loaded icons to read again. The old picture stays until the new one is ready.
    outdated: BTreeSet<TaskIconSource>,
}

impl TaskIconCache {
    /// Packaged applications supply different icons for light and dark themes.
    fn theme_changed(&mut self) {
        self.outdated = self.loaded.keys().cloned().collect();
    }

    fn icon(&mut self, source: TaskIconSource) -> Option<IconData> {
        let icon = self.loaded.get(&source).cloned().flatten();
        self.requested.insert(source);
        icon
    }

    fn collect(&mut self) -> bool {
        let Some(receiver) = self.in_flight.as_ref() else {
            return false;
        };
        let results = match receiver.try_recv() {
            Ok(results) => results,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.in_flight = None;
                return false;
            }
        };
        self.in_flight = None;
        let mut changed = false;
        for (source, icon) in results {
            if self.requested.contains(&source) {
                changed |= icon.is_some();
                self.loaded.insert(source, icon);
            }
        }
        changed
    }

    fn request_missing(
        &mut self,
        executor: &gpui::BackgroundExecutor,
        wake: &async_channel::Sender<()>,
    ) {
        if self.in_flight.is_some() {
            return;
        }
        // Keep native file and window icon calls off the UI thread with only
        // one bounded batch in flight, even if the window inventory changes.
        let sources = self
            .requested
            .iter()
            .filter(|source| {
                !self.loaded.contains_key(*source) || self.outdated.contains(*source)
            })
            .take(16)
            .cloned()
            .collect::<Vec<_>>();
        for source in &sources {
            self.outdated.remove(source);
        }
        if sources.is_empty() {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        self.in_flight = Some(receiver);
        let wake = wake.clone();
        executor
            .spawn(async move {
                let results = sources
                    .into_iter()
                    .map(|source| {
                        let icon = source.load();
                        (source, icon)
                    })
                    .collect();
                if sender.send(results).is_ok() {
                    let _ = wake.try_send(());
                }
            })
            .detach();
    }
}

fn visible_tasks(
    windows: Vec<OwnedTaskWindow>,
    pin_order: &[String],
    combine_groups: bool,
    icon_edge: u32,
    icon_cache: &mut TaskIconCache,
    attention_windows: &BTreeSet<(isize, u32)>,
    minimized_window_shelf: Option<&Rc<RefCell<MinimizedWindowShelf>>>,
    routing: Option<&TaskbarWindowRouting>,
    monitor_for_window: impl Fn(isize) -> Option<String>,
) -> TaskbarTasks {
    let windows = if let Some(shelf) = minimized_window_shelf {
        reconcile_minimized_window_shelf(shelf, &windows);
        shelf.borrow().task_windows(windows)
    } else {
        windows
    };
    icon_cache.requested.clear();
    begin_task_arrangement(&windows, pin_order);
    let mut compose = |windows| {
        group_task_windows(windows, pin_order, combine_groups, icon_edge, icon_cache, attention_windows)
    };
    let tasks = if let Some(routing) = routing {
        let mut windows_by_monitor = BTreeMap::<String, Vec<_>>::new();
        for window in windows {
            let monitor = monitor_for_window(window.hwnd_identity)
                .filter(|monitor| routing.displays.contains(monitor))
                .unwrap_or_else(|| routing.primary.clone());
            windows_by_monitor.entry(monitor).or_default().push(window);
        }
        TaskbarTasks {
            shared: Vec::new(),
            by_monitor: Some(routing.displays.iter().map(|monitor| {
                (monitor.clone(), compose(windows_by_monitor.remove(monitor).unwrap_or_default()))
            }).collect()),
        }
    } else {
        TaskbarTasks { shared: compose(windows), by_monitor: None }
    };
    icon_cache.loaded.retain(|source, _| icon_cache.requested.contains(source));
    tasks
}

/// Buttons shrink to icons before this limit is reached on common displays.
const MAX_TASKBAR_ITEMS: usize = 128;

thread_local! {
    static TASK_FIRST_SEEN: RefCell<(u64, BTreeMap<String, u64>)> =
        const { RefCell::new((0, BTreeMap::new())) };
}

/// Keeps buttons in the order their applications and windows were first seen.
/// Closing the last window of an application gives up its place.
fn task_open_order(grouped: &mut BTreeMap<String, Vec<OwnedTaskWindow>>) -> BTreeMap<String, u64> {
    TASK_FIRST_SEEN.with(|seen| {
        let (next, seen) = &mut *seen.borrow_mut();
        let live = grouped
            .iter()
            .flat_map(|(application, windows)| {
                std::iter::once(application.as_str())
                    .chain(windows.iter().map(|window| window.window_identity.as_str()))
            })
            .collect::<BTreeSet<_>>();
        seen.retain(|key, _| live.contains(key.as_str()));
        for key in &live {
            if !seen.contains_key(*key) {
                *next += 1;
                seen.insert((*key).to_owned(), *next);
            }
        }
        for windows in grouped.values_mut() {
            windows.sort_by_key(|window| seen.get(&window.window_identity).copied());
        }
        grouped
            .keys()
            .filter_map(|application| Some((application.clone(), *seen.get(application)?)))
            .collect()
    })
}

/// Where the user dragged the task buttons during this session.
#[derive(Default)]
struct TaskArrangement {
    /// Lowercase application ids from first to last.
    applications: Vec<String>,
    /// Application and single window of each button that was last shown.
    buttons: BTreeMap<String, (String, Option<String>)>,
}

thread_local! {
    static TASK_ARRANGEMENT: RefCell<TaskArrangement> = RefCell::default();
}

/// Forgets applications that left the taskbar before the buttons are composed.
fn begin_task_arrangement(windows: &[OwnedTaskWindow], pin_order: &[String]) {
    let live = windows
        .iter()
        .map(|window| window.application_identity.to_lowercase())
        .chain(pin_order.iter().map(|pin| pin.to_lowercase()))
        .collect::<BTreeSet<_>>();
    TASK_ARRANGEMENT.with(|arrangement| {
        let mut arrangement = arrangement.borrow_mut();
        arrangement.applications.retain(|application| live.contains(application));
        arrangement.buttons.clear();
    });
}

/// Puts one task button right before or after another one.
fn move_task_button(source: &str, target: &str, after: bool) -> bool {
    TASK_ARRANGEMENT.with(|arrangement| {
        let mut arrangement = arrangement.borrow_mut();
        let (Some((source_application, source_window)), Some((target_application, target_window))) = (
            arrangement.buttons.get(source).cloned(),
            arrangement.buttons.get(target).cloned(),
        ) else {
            return false;
        };
        if source_application.eq_ignore_ascii_case(&target_application) {
            let mut windows = arrangement
                .buttons
                .values()
                .filter(|(application, _)| application.eq_ignore_ascii_case(&source_application))
                .filter_map(|(_, window)| window.clone())
                .collect::<Vec<_>>();
            source_window.zip(target_window).is_some_and(|(source, target)| {
                TASK_FIRST_SEEN.with(|seen| {
                    let seen = &mut seen.borrow_mut().1;
                    windows.sort_by_key(|window| seen.get(window).copied());
                    let places = windows
                        .iter()
                        .filter_map(|window| seen.get(window).copied())
                        .collect::<Vec<_>>();
                    if places.len() != windows.len()
                        || !place_taskbar_item(&mut windows, &source, &target, after)
                    {
                        return false;
                    }
                    for (window, place) in windows.iter().zip(places) {
                        seen.insert(window.clone(), place);
                    }
                    true
                })
            })
        } else {
            place_taskbar_item(
                &mut arrangement.applications,
                &source_application.to_lowercase(),
                &target_application.to_lowercase(),
                after,
            )
        }
    })
}

/// The stable ids of the task buttons in the order the arrangement puts them.
fn arranged_task_buttons() -> Vec<String> {
    TASK_ARRANGEMENT.with(|arrangement| {
        let arrangement = arrangement.borrow();
        TASK_FIRST_SEEN.with(|seen| {
            let seen = &seen.borrow().1;
            let mut buttons = arrangement
                .buttons
                .iter()
                .map(|(stable_id, (application, window))| {
                    let application = application.to_lowercase();
                    (
                        arrangement
                            .applications
                            .iter()
                            .position(|placed| *placed == application)
                            .unwrap_or(usize::MAX),
                        window.as_ref().and_then(|window| seen.get(window).copied()),
                        stable_id.clone(),
                    )
                })
                .collect::<Vec<_>>();
            buttons.sort();
            buttons.into_iter().map(|(_, _, stable_id)| stable_id).collect()
        })
    })
}

/// The pinned applications in the order of their buttons.
fn arranged_pins(pins: &[String]) -> Vec<String> {
    let mut pins = pins.to_vec();
    TASK_ARRANGEMENT.with(|arrangement| {
        let arrangement = arrangement.borrow();
        pins.sort_by_cached_key(|pin| {
            let pin = pin.to_lowercase();
            arrangement
                .applications
                .iter()
                .position(|application| *application == pin)
                .unwrap_or(usize::MAX)
        });
    });
    pins
}

fn task_button_application(stable_id: &str) -> Option<String> {
    TASK_ARRANGEMENT.with(|arrangement| {
        arrangement.borrow().buttons.get(stable_id).map(|(application, _)| application.clone())
    })
}

/// The next window for a wheel or click step, or `None` when there is nowhere to go. `order`
/// lists the windows from first to last; the walk wraps around at both ends.
fn step_window(order: &[isize], current: Option<isize>, forward: bool) -> Option<isize> {
    let count = order.len();
    let next = match current.and_then(|current| order.iter().position(|hwnd| *hwnd == current)) {
        Some(index) if forward => (index + 1) % count,
        Some(index) => (index + count - 1) % count,
        None if count == 0 => return None,
        None if forward => 0,
        None => count - 1,
    };
    Some(order[next]).filter(|next| Some(*next) != current)
}

/// Brings the window for a click on a grouped button forward. Returns `false` when the click
/// should open the previews instead.
fn activate_group_window(group: &[isize], click: TaskGroupClick) -> bool {
    use platform_win::common::taskbar::{WindowAction, apply_switchable_window_action};

    let Ok(windows) = snapshot_task_windows() else {
        return false;
    };
    let current = windows
        .iter()
        .find(|window| window.foreground && group.contains(&window.hwnd_identity))
        .map(|window| window.hwnd_identity);
    let target = match click {
        TaskGroupClick::Previews => None,
        TaskGroupClick::LastWindow if current.is_some() => None,
        // The snapshot lists windows from the top of the screen's stack down.
        _ if current.is_none() => windows
            .iter()
            .find(|window| group.contains(&window.hwnd_identity) && !window.minimized)
            .map(|window| window.hwnd_identity)
            .or_else(|| group.first().copied()),
        _ => step_window(group, current, true),
    };
    let Some(window) = target.and_then(|target| {
        windows.iter().find(|window| window.hwnd_identity == target)
    }) else {
        return false;
    };
    let activated =
        apply_switchable_window_action(&window.window_identity, WindowAction::RestoreAndActivate);
    trace_action(if activated.is_ok() { "task:group-window-activated" } else { "task:group-window-rejected" });
    true
}

/// Applies a middle click or wheel choice to every window behind a task button.
fn apply_task_gesture(
    stable_id: &str,
    gesture: TaskGesture,
    minimized_window_shelf: &Rc<RefCell<MinimizedWindowShelf>>,
) {
    use platform_win::common::taskbar::{WindowAction, apply_switchable_window_action};

    if pinned_application(stable_id).is_some() {
        return;
    }
    let group = group_window_ids(stable_id);
    if gesture == TaskGesture::Activate && group.len() > 1 {
        activate_group_window(&group, TaskGroupClick::Cycle);
        return;
    }
    let action = match gesture {
        TaskGesture::Activate => WindowAction::RestoreAndActivate,
        TaskGesture::Minimize => WindowAction::Minimize,
        TaskGesture::Close => WindowAction::Close,
        _ => return,
    };
    let targets = if group.is_empty() { task_hwnd(stable_id).into_iter().collect() } else { group };
    let Ok(windows) = snapshot_task_windows() else {
        return;
    };
    for window in windows.iter().filter(|window| targets.contains(&window.hwnd_identity)) {
        if action == WindowAction::Minimize && window.minimized {
            continue;
        }
        let applied = apply_switchable_window_action(&window.window_identity, action);
        trace_action(if applied.is_ok() { "task:gesture-applied" } else { "task:gesture-rejected" });
    }
    if action == WindowAction::Minimize {
        reconcile_minimized_window_shelf_snapshot(minimized_window_shelf);
    }
}

/// Moves to the window whose task button comes next.
fn switch_window_by_wheel(forward: bool, skip_minimized: bool) {
    use platform_win::common::taskbar::{WindowAction, apply_switchable_window_action};

    let Ok(windows) = snapshot_task_windows() else {
        return;
    };
    let order = arranged_task_buttons()
        .iter()
        .filter(|stable_id| pinned_application(stable_id).is_none())
        .flat_map(|stable_id| {
            let group = group_window_ids(stable_id);
            if group.is_empty() { task_hwnd(stable_id).into_iter().collect() } else { group }
        })
        .filter(|hwnd| {
            windows
                .iter()
                .any(|window| window.hwnd_identity == *hwnd && !(skip_minimized && window.minimized))
        })
        .collect::<Vec<_>>();
    let current = windows.iter().find(|window| window.foreground).map(|window| window.hwnd_identity);
    if let Some(window) = step_window(&order, current, forward)
        .and_then(|next| windows.iter().find(|window| window.hwnd_identity == next))
    {
        let activated =
            apply_switchable_window_action(&window.window_identity, WindowAction::RestoreAndActivate);
        trace_action(if activated.is_ok() { "taskbar:wheel-switched" } else { "taskbar:wheel-switch-rejected" });
    }
}

#[cfg(windows)]
fn show_task_window_menu(stable_id: &str) {
    if pinned_application(stable_id).is_some() || !group_window_ids(stable_id).is_empty() {
        return;
    }
    let shown = task_hwnd(stable_id)
        .is_some_and(|hwnd| platform_win::common::taskbar::show_window_system_menu(hwnd).is_ok());
    trace_action(if shown { "task:window-menu-shown" } else { "task:window-menu-rejected" });
}

#[cfg(not(windows))]
fn show_task_window_menu(_: &str) {}

#[cfg(windows)]
fn launch_task_elevated(stable_id: &str, executor: &gpui::BackgroundExecutor) {
    let Some(application) = task_button_application(stable_id) else {
        return;
    };
    executor
        .spawn(async move {
            use platform_win::common::desktop::{
                AssociationAdmission, launch_desktop_application_elevated,
            };
            let launched = matches!(
                launch_desktop_application_elevated(Path::new(&application)),
                Ok(AssociationAdmission::Launched)
            );
            trace_action(if launched {
                "task:elevated-instance-launched"
            } else {
                "task:elevated-instance-rejected"
            });
        })
        .detach();
}

#[cfg(not(windows))]
fn launch_task_elevated(_: &str, _: &gpui::BackgroundExecutor) {}

/// Arranges the open windows of one monitor, as the Windows taskbar menu does.
#[cfg(windows)]
fn arrange_monitor_windows(command: TaskbarContextCommand, monitor: &MonitorRecord) {
    use platform_win::common::taskbar::{WindowArrangement, arrange_windows, task_window_monitor_name};

    let arrangement = match command {
        TaskbarContextCommand::CascadeWindows => WindowArrangement::Cascade,
        TaskbarContextCommand::StackWindows => WindowArrangement::Stacked,
        _ => WindowArrangement::SideBySide,
    };
    let windows = snapshot_task_windows()
        .unwrap_or_default()
        .into_iter()
        .filter(|window| window.is_switchable() && window.visible && !window.minimized)
        .map(|window| window.hwnd_identity)
        .filter(|&window| {
            task_window_monitor_name(window).is_some_and(|name| name == monitor.device_name)
        })
        .collect::<Vec<_>>();
    let area = &monitor.work_area;
    let arranged = arrange_windows(arrangement, &windows, (area.left, area.top, area.right, area.bottom));
    trace_action(if arranged { "taskbar:windows-arranged" } else { "taskbar:windows-arrange-rejected" });
}

#[cfg(not(windows))]
fn arrange_monitor_windows(_: TaskbarContextCommand, _: &MonitorRecord) {}

#[cfg(windows)]
fn open_start_context_menu(catalog: Catalog) {
    let opened = platform_win::common::quick_link_menu::show_quick_link_menu(
        &catalog.t("desktop-start-context-administrator"),
    );
    trace_action(if opened { "start:quick-link-menu" } else { "start:quick-link-menu-unavailable" });
}

#[cfg(not(windows))]
fn open_start_context_menu(_: Catalog) {}

/// Time that dragged files rest on a button before its window comes forward.
const TASK_DRAG_ACTIVATE_MS: u64 = 500;

fn group_task_windows(
    windows: Vec<OwnedTaskWindow>,
    pin_order: &[String],
    combine_groups: bool,
    icon_edge: u32,
    icon_cache: &mut TaskIconCache,
    attention_windows: &BTreeSet<(isize, u32)>,
) -> Vec<AccessibleTask> {
    let mut grouped = BTreeMap::<String, Vec<OwnedTaskWindow>>::new();
    for window in windows.into_iter().filter(|window| {
        window.visible && !window.tool_window && !window.cloaked && !window.owned_transient
    }) {
        grouped
            .entry(window.application_identity.clone())
            .or_default()
            .push(window);
    }
    let order = task_open_order(&mut grouped);
    let mut present = grouped.keys().map(|application| application.to_ascii_lowercase()).collect::<BTreeSet<_>>();
    let mut closed_pins = Vec::new();
    for pin in pin_order {
        if platform_win::common::desktop::is_desktop_executable_path(Path::new(pin))
            && present.insert(pin.to_ascii_lowercase())
        {
            closed_pins.push((pin.clone(), Vec::new()));
        }
    }
    let mut groups = if combine_groups {
        grouped.into_iter().collect::<Vec<_>>()
    } else {
        grouped
            .into_iter()
            .flat_map(|(application, windows)| {
                windows
                    .into_iter()
                    .map(move |window| (application.clone(), vec![window]))
            })
            .collect::<Vec<_>>()
    };
    groups.extend(closed_pins);
    groups.sort_by(|(left, _), (right, _)| {
        let left_pin = pin_order.iter().position(|pin| pin.eq_ignore_ascii_case(left));
        let right_pin = pin_order.iter().position(|pin| pin.eq_ignore_ascii_case(right));
        left_pin
            .unwrap_or(usize::MAX)
            .cmp(&right_pin.unwrap_or(usize::MAX))
            .then_with(|| order.get(left).cmp(&order.get(right)))
            .then_with(|| left.cmp(right))
    });
    // New applications take the next free place. The stable sort keeps the
    // windows of one application together.
    TASK_ARRANGEMENT.with(|arrangement| {
        let mut arrangement = arrangement.borrow_mut();
        for (application, _) in &groups {
            let application = application.to_lowercase();
            if !arrangement.applications.contains(&application) {
                arrangement.applications.push(application);
            }
        }
        groups.sort_by_cached_key(|(application, _)| {
            let application = application.to_lowercase();
            arrangement.applications.iter().position(|placed| *placed == application)
        });
    });
    groups.into_iter()
        .take(MAX_TASKBAR_ITEMS)
        .map(|(application, windows)| {
            let pinned_application = pin_order.iter()
                .find(|pin| pin.eq_ignore_ascii_case(&application))
                .cloned();
            let group_size = windows.len();
            let stable_id = if group_size == 0 {
                format!("{PINNED_TASK_PREFIX}{application}")
            } else if group_size == 1 {
                windows[0].window_identity.clone()
            } else {
                format!(
                    "task-group:{}",
                    windows
                        .iter()
                        .map(|window| format!("{:X}", window.hwnd_identity as usize))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            };
            let name = if group_size == 1 && !windows[0].title.is_empty() {
                windows[0].title.clone()
            } else {
                Path::new(&application)
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or(&application)
                    .to_owned()
            };
            let launch_target = Path::new(&application).is_absolute().then(|| application.clone());
            TASK_ARRANGEMENT.with(|arrangement| {
                arrangement.borrow_mut().buttons.insert(
                    stable_id.clone(),
                    (
                        application.clone(),
                        (group_size == 1).then(|| windows[0].window_identity.clone()),
                    ),
                );
            });
            let icon = icon_cache.icon(TaskIconSource {
                window: windows.first().map(|window| (window.hwnd_identity, window.process_id)),
                application,
                edge: icon_edge,
            });
            AccessibleTask {
                stable_id,
                pinned_application,
                launch_target,
                name,
                icon,
                role: "button",
                active: windows.iter().any(|window| window.foreground),
                minimized: group_size != 0 && windows.iter().all(|window| window.minimized),
                attention: windows.iter().any(|window| {
                    attention_windows.contains(&(window.hwnd_identity, window.process_id))
                        && !window.foreground
                }),
                group_size,
                available: true,
                actions: if group_size == 0 {
                    vec![TaskAction::Focus, TaskAction::Invoke]
                } else {
                    vec![TaskAction::Focus, TaskAction::Select, TaskAction::Invoke, TaskAction::Minimize, TaskAction::Restore]
                },
            }
        })
        .collect()
}

fn verification_state_tasks() -> Vec<AccessibleTask> {
    [
        ("active", true, false, false, 1, true),
        ("minimized", false, true, false, 1, true),
        ("attention", false, false, true, 1, true),
        ("group", false, false, false, 3, true),
        ("unavailable", false, false, false, 1, false),
    ]
    .into_iter()
    .map(
        |(state, active, minimized, attention, group_size, available)| AccessibleTask {
            stable_id: format!("verification-state:{state}"),
            pinned_application: None,
            launch_target: None,
            name: format!("State {state}"),
            icon: None,
            role: "button",
            active,
            minimized,
            attention,
            group_size,
            available,
            actions: if available {
                vec![TaskAction::Focus, TaskAction::Select, TaskAction::Invoke]
            } else {
                vec![TaskAction::Focus]
            },
        },
    )
    .collect()
}

fn verification_task_overlay(task: &AccessibleTask) -> taskbar_ui::TaskOverlay {
    let progress = if task.stable_id.ends_with(":active") {
        ProgressState::Normal(420)
    } else if task.stable_id.ends_with(":minimized") {
        ProgressState::Paused(650)
    } else if task.stable_id.ends_with(":attention") {
        ProgressState::Error(300)
    } else if task.stable_id.ends_with(":group") {
        ProgressState::Indeterminate
    } else {
        ProgressState::None
    };
    taskbar_ui::TaskOverlay {
        progress,
        attention: task.attention,
        attention_phase_on: task.attention,
        animation_phase: 350,
        ..Default::default()
    }
}

fn hwnd(window: &gpui::Window) -> Result<isize, &'static str> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| "gpui-window-handle")?;
    #[cfg(windows)]
    {
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return Err("gpui-non-win32-hwnd");
        };
        Ok(handle.hwnd.get())
    }
    // The Linux platform layer addresses windows by their X11 window id.
    #[cfg(not(windows))]
    match handle.as_raw() {
        RawWindowHandle::Xlib(handle) => isize::try_from(handle.window).map_err(|_| "gpui-x11-window"),
        RawWindowHandle::Xcb(handle) => Ok(handle.window.get() as isize),
        _ => Err("gpui-non-x11-window"),
    }
}

#[cfg(windows)]
fn gpui_platform() -> Result<Rc<dyn gpui::Platform>, &'static str> {
    let platform = gpui_windows::WindowsPlatform::new(false).map_err(|_| "gpui-platform")?;
    Ok(Rc::new(platform))
}

/// Linux picks Wayland or X11 from the session; `main` steers GNOME Wayland
/// sessions to XWayland so the panels can be positioned as docks.
#[cfg(target_os = "linux")]
fn gpui_platform() -> Result<Rc<dyn gpui::Platform>, &'static str> {
    Ok(gpui_linux::current_platform(false))
}

#[cfg(windows)]
fn return_to_default_shell() -> Result<(), String> {
    crate::restore_default_explorer_registration().and_then(|_| {
        platform_win::common::explorer_recovery::recover_explorer_shell()
            .map(|_| ())
            .map_err(str::to_owned)
    })
}

/// Linux never replaces the desktop shell, so quitting hands the session back
/// to the desktop environment's own panels.
#[cfg(not(windows))]
fn return_to_default_shell() -> Result<(), String> {
    Ok(())
}

fn options(
    monitor: &MonitorRecord,
    taskbar: bool,
    interactive: bool,
    shell: bool,
    taskbar_rows: u8,
) -> WindowOptions {
    let scale = monitor.dpi_x as f32 / 96.0;
    let width = (monitor.bounds.right - monitor.bounds.left) as f32 / scale;
    let height = if taskbar {
        WindowsGuiMetrics::taskbar_height(taskbar_rows)
    } else if interactive {
        (monitor.work_area.bottom - monitor.work_area.top) as f32 / scale
    } else {
        (monitor.bounds.bottom - monitor.bounds.top) as f32 / scale
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(
                px(monitor.bounds.left as f32 / scale),
                px(if taskbar {
                    (if shell {
                        monitor.bounds.bottom
                    } else {
                        monitor.work_area.bottom
                    }) as f32
                        / scale
                        - height
                } else {
                    (if interactive {
                        monitor.work_area.top
                    } else {
                        monitor.bounds.top
                    }) as f32
                        / scale
                }),
            ),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: interactive,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: taskbar,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TaskbarPhysicalGeometry {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    bottom: i32,
}

const TASKBAR_MONITOR_RECONCILE_INTERVAL: Duration = Duration::from_secs(2);
const TASKBAR_MONITOR_RETRY_INTERVAL: Duration = Duration::from_millis(500);
const TASKBAR_GEOMETRY_SETTLE: Duration = Duration::from_secs(3);
const TASKBAR_GEOMETRY_SETTLE_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone)]
struct TaskbarAutoHideRuntime {
    monitor: Arc<Mutex<Option<MonitorRecord>>>,
    state: Rc<RefCell<AutoHideState>>,
    enabled: Rc<RefCell<bool>>,
    visibility_hold: Rc<dyn Fn() -> bool>,
    fast_hidden: Arc<AtomicBool>,
    fast_enabled: Arc<AtomicBool>,
    fast_rows: Arc<AtomicU64>,
    top_edge: Arc<AtomicBool>,
    stop_reveal_worker: Arc<AtomicBool>,
    reveal_worker: Rc<RefCell<Option<std::thread::JoinHandle<()>>>>,
    restore_appbar: Rc<Cell<bool>>,
}

struct LiveTaskbar {
    monitor_name: String,
    monitor: Arc<Mutex<Option<MonitorRecord>>>,
    handle: gpui::WindowHandle<TaskbarView>,
    auto_hide: Option<TaskbarAutoHideRuntime>,
    start: Rc<RefCell<Option<gpui::WindowHandle<StartView>>>>,
    task_view: Rc<RefCell<Option<gpui::WindowHandle<TaskViewSurface>>>>,
    show_desktop: Rc<RefCell<ShowDesktopSession>>,
    task_preview: TaskFlyoutSlot,
    hover_preview: Rc<RefCell<HoverPreviewController>>,
    active_preview_hwnd: Rc<Cell<isize>>,
    system_flyout: Rc<RefCell<Option<(SystemFlyoutKind, gpui::WindowHandle<SystemFlyoutView>)>>>,
    dismiss_popups: Box<dyn Fn(&mut App)>,
}

impl LiveTaskbar {
    fn reconcile_task_preview(&self, app: &mut App, tasks: &[AccessibleTask]) {
        let contains = |stable_id: &str| tasks.iter().any(|task| task.stable_id == stable_id);
        let removed = self.task_preview.borrow().as_ref()
            .is_some_and(|preview| !contains(&preview.stable_id));
        self.hover_preview.borrow_mut().reconcile_tasks(contains, removed);
        if removed {
            let preview = self.task_preview.borrow_mut().take();
            self.active_preview_hwnd.set(0);
            if let Some(preview) = preview {
                let _ = preview.handle.update(app, |_, window, _| window.remove_window());
                trace_action("task-preview:anchor-removed");
            }
        }
    }

    fn is_attached(&self) -> bool {
        self.monitor.lock().is_ok_and(|monitor| monitor.is_some())
    }

    fn update_monitor(
        &self,
        app: &mut App,
        attached: Option<&AttachedTaskbarMonitor>,
        applied: &mut Option<TaskbarPhysicalGeometry>,
        leases: &mut [ControlledShellCapability],
        settings: &TaskbarSettings,
    ) -> Result<(), String> {
        let Some(runtime) = &self.auto_hide else {
            return Ok(());
        };
        if attached.is_none() && self.is_attached() {
            (self.dismiss_popups)(app);
        }
        self.handle
            .update(app, |_, window, _| {
                apply_taskbar_monitor_update(
                    runtime,
                    hwnd(window)?,
                    attached,
                    applied,
                    leases,
                    settings,
                )
            })
            .map_err(|error| error.to_string())?
    }

    /// Reserves the taskbar edge again after Explorer lost all registrations.
    fn restore_appbar(
        &self,
        app: &mut App,
        leases: &mut [ControlledShellCapability],
        settings: &TaskbarSettings,
    ) -> Result<(), String> {
        let Some(monitor) = self.auto_hide.as_ref().and_then(TaskbarAutoHideRuntime::current_monitor)
        else {
            return Ok(());
        };
        if settings.auto_hide {
            return Ok(());
        }
        let geometry = taskbar_physical_geometry_at(&monitor, true, settings.rows, settings.edge);
        self.handle
            .update(app, |_, window, _| {
                let raw = hwnd(window)?;
                let Some(lease) = leases.iter_mut().find(|lease| lease.owns_window(raw)) else {
                    return Ok(());
                };
                lease.register_appbar()?;
                lease.reserve_taskbar_edge(
                    ScreenRect {
                        left: monitor.bounds.left,
                        top: monitor.bounds.top,
                        right: monitor.bounds.right,
                        bottom: monitor.bounds.bottom,
                    },
                    geometry.height,
                    settings.edge,
                )?;
                Ok(())
            })
            .map_err(|error| error.to_string())?
    }
}

/// Runs the same action as a click on the taskbar item at this position.
fn invoke_taskbar_item(
    app: &mut App,
    taskbars: &[LiveTaskbar],
    primary_monitor: Option<&str>,
    tasks: &TaskbarTasks,
    item: usize,
) -> bool {
    let task = tasks
        .for_monitor(primary_monitor.unwrap_or_default())
        .get(item)
        .map(|task| task.stable_id.clone());
    let callback = taskbar_panel_callback(
        app, taskbars, primary_monitor,
        |_| false,
        |callbacks| Rc::clone(&callbacks.task),
    );
    if let (Some(task), Some(callback)) = (task, callback) {
        callback(&task, false, false, app);
        true
    } else {
        false
    }
}

fn taskbar_panel_callback<T>(
    app: &mut App,
    taskbars: &[LiveTaskbar],
    primary_monitor: Option<&str>,
    is_open: impl Fn(&LiveTaskbar) -> bool,
    callback: impl Fn(&TaskbarCallbacks) -> T,
) -> Option<T> {
    let attached = || taskbars.iter().filter(|surface| surface.is_attached());
    let closed = || attached().filter(|surface| !is_open(surface));
    let is_primary = |surface: &LiveTaskbar| primary_monitor == Some(surface.monitor_name.as_str());
    attached()
        .filter(|surface| is_open(surface))
        .chain(closed().filter(|surface| is_primary(surface)))
        .chain(closed().filter(|surface| !is_primary(surface)))
        .find_map(|surface| {
            surface
                .handle
                .update(app, |view, _, _| view.callbacks.as_ref().map(&callback))
                .ok()
                .flatten()
        })
}

fn invoke_taskbar_launcher(
    app: &mut App,
    taskbars: &[LiveTaskbar],
    primary_monitor: Option<&str>,
    invocation: LauncherInvocation,
) -> bool {
    let callback = taskbar_panel_callback(
        app, taskbars, primary_monitor,
        |surface| surface.start.borrow().is_some(),
        |callbacks| Rc::clone(&callbacks.start),
    );
    if let Some(callback) = callback {
        callback(invocation, app);
        true
    } else {
        false
    }
}

fn invoke_taskbar_task_view(app: &mut App, taskbars: &[LiveTaskbar], primary_monitor: Option<&str>) -> bool {
    let callback = taskbar_panel_callback(
        app, taskbars, primary_monitor,
        |surface| surface.task_view.borrow().is_some(),
        |callbacks| Rc::clone(&callbacks.task_view),
    );
    if let Some(callback) = callback {
        callback(app);
        true
    } else {
        false
    }
}

fn invoke_taskbar_system_flyout(
    app: &mut App, taskbars: &[LiveTaskbar], primary_monitor: Option<&str>, kind: SystemFlyoutKind,
) -> bool {
    let callback = taskbar_panel_callback(
        app, taskbars, primary_monitor,
        |surface| surface.system_flyout.borrow().is_some(),
        |callbacks| Rc::clone(&callbacks.system_flyout),
    );
    if let Some(callback) = callback {
        callback(kind, app);
        true
    } else {
        false
    }
}

fn admitted_taskbar_monitors(monitors: Vec<MonitorRecord>, all_monitors: bool) -> Vec<MonitorRecord> {
    monitors
        .into_iter()
        .filter(|monitor| all_monitors || monitor.primary)
        .collect()
}

type OpenTaskbar = dyn Fn(&mut App, MonitorRecord, Vec<AccessibleTask>, bool)
    -> Result<LiveTaskbar, &'static str>;

fn open_discovered_taskbars(
    app: &mut App,
    taskbars: &RefCell<Vec<LiveTaskbar>>,
    monitors: &[MonitorRecord],
    tasks: &TaskbarTasks,
    open: &OpenTaskbar,
) {
    for monitor in monitors {
        if taskbars
            .borrow()
            .iter()
            .any(|surface| surface.monitor_name == monitor.device_name)
        {
            continue;
        }
        match open(app, monitor.clone(), tasks.for_monitor(&monitor.device_name).to_vec(), false) {
            Ok(surface) => {
                taskbars.borrow_mut().push(surface);
                trace_action("taskbar:monitor-discovered");
            }
            Err(error) => report_error("taskbar:monitor-open", error),
        }
    }
}

fn verify_discovered_taskbar(
    app: &mut App,
    taskbars: &RefCell<Vec<LiveTaskbar>>,
    primary: &MonitorRecord,
    tasks: &TaskbarTasks,
    open: &OpenTaskbar,
    leases: &RefCell<Vec<ControlledShellCapability>>,
    settings: &TaskbarSettings,
) -> Result<(), &'static str> {
    let first = taskbars
        .borrow()
        .first()
        .map(|surface| surface.handle)
        .ok_or("taskbar fixture has no primary surface")?;
    let mut secondary = primary.clone();
    secondary.primary = false;
    secondary.device_name = "virtual-hotplug-secondary".into();
    let width = primary.bounds.right - primary.bounds.left;
    secondary.bounds.left += width;
    secondary.bounds.right += width;
    secondary.work_area.left += width;
    secondary.work_area.right += width;
    let displays = vec![primary.clone(), secondary];

    let primary_only = admitted_taskbar_monitors(displays.clone(), false);
    open_discovered_taskbars(app, taskbars, &primary_only, tasks, open);
    if taskbars.borrow().len() != 1 {
        return Err("primary-only discovery created an extra taskbar");
    }

    let monitors = admitted_taskbar_monitors(displays, true);
    open_discovered_taskbars(app, taskbars, &monitors, tasks, open);
    let (new_taskbar, new_start) = {
        let live = taskbars.borrow();
        if live.len() != 2 || live[0].handle.window_id() != first.window_id() {
            return Err("discovery did not preserve the existing taskbar and create a second");
        }
        let surface = &live[1];
        if !Rc::ptr_eq(&live[0].show_desktop, &surface.show_desktop) {
            return Err("starting Show Desktop on one display must be reversible on another");
        }
        trace_action("taskbar:shared-show-desktop-session-verified");
        (surface.handle, Rc::clone(&surface.start))
    };
    open_discovered_taskbars(app, taskbars, &monitors, tasks, open);
    if taskbars.borrow().len() != 2 {
        return Err("repeated discovery created a duplicate taskbar");
    }

    let open_start = new_taskbar
        .update(app, |view, _, _| {
            view.callbacks.as_ref().map(|callbacks| Rc::clone(&callbacks.start))
        })
        .ok()
        .flatten()
        .ok_or("new taskbar is missing Start callback")?;
    let mut switched = monitors.clone();
    switched[0].primary = false;
    switched[1].primary = true;
    let new_primary = primary_taskbar_monitor(&switched).map(|monitor| monitor.device_name.as_str());
    let old_primary = Some(primary.device_name.as_str());
    if !invoke_taskbar_launcher(app, &taskbars.borrow(), new_primary, LauncherInvocation::FocusSearch)
        || taskbars.borrow()[0].start.borrow().is_some()
    {
        return Err("launcher did not use the updated primary display");
    }
    let opened = new_start.borrow().ok_or("new taskbar could not open Start")?;
    trace_action("taskbar:launcher-primary-switch-verified");
    if !invoke_taskbar_launcher(app, &taskbars.borrow(), old_primary, LauncherInvocation::FocusSearch)
        || new_start.borrow().as_ref().map(|handle| handle.window_id()) != Some(opened.window_id())
        || taskbars.borrow()[0].start.borrow().is_some()
    {
        return Err("launcher shortcut did not reuse Start on the secondary display");
    }
    if !invoke_taskbar_launcher(app, &taskbars.borrow(), old_primary, LauncherInvocation::ToggleStart) {
        return Err("launcher shortcut could not toggle Start on the secondary display");
    }
    if new_start.borrow().is_some() {
        return Err("new taskbar could not close Start");
    }
    open_start(LauncherInvocation::FocusSearch, app);
    let before_detach = new_start.borrow().ok_or("secondary Start did not reopen")?;
    let mut applied = None;
    let live = taskbars.borrow();
    let surface = &live[1];
    surface.update_monitor(app, None, &mut applied, &mut leases.borrow_mut(), settings)
        .map_err(|_| "detaching the secondary taskbar failed")?;
    if surface.is_attached()
        || new_start.borrow().is_some()
        || before_detach.update(app, |_, _, _| ()).is_ok()
    {
        return Err("secondary Start survived after its taskbar detached");
    }
    if !invoke_taskbar_launcher(app, &live, new_primary, LauncherInvocation::FocusSearch)
        || live[0].start.borrow().is_none()
    {
        return Err("launcher could not move to the remaining display after detach");
    }
    invoke_taskbar_launcher(app, &live, new_primary, LauncherInvocation::ToggleStart);
    let monitor = &monitors[1];
    let update = AttachedTaskbarMonitor {
        monitor: monitor.clone(),
        placement: Some(taskbar_physical_geometry_at(monitor, false, settings.rows, settings.edge)),
        edge: settings.edge,
    };
    surface.update_monitor(app, Some(&update), &mut applied, &mut leases.borrow_mut(), settings)
        .map_err(|_| "reattaching the secondary taskbar failed")?;
    open_start(LauncherInvocation::FocusSearch, app);
    if !surface.is_attached() || new_start.borrow().is_none() {
        return Err("the reattached taskbar could not open Start again");
    }
    open_start(LauncherInvocation::ToggleStart, app);
    if !invoke_taskbar_task_view(app, &live, new_primary)
        || surface.task_view.borrow().is_none()
        || live[0].task_view.borrow().is_some()
        || !invoke_taskbar_task_view(app, &live, old_primary)
        || surface.task_view.borrow().is_some()
        || live[0].task_view.borrow().is_some()
    {
        return Err("task view did not open on the new primary display and close on the same display");
    }
    trace_action("taskbar:task-view-primary-switch-verified");
    for kind in [SystemFlyoutKind::Calendar, SystemFlyoutKind::NetworkPower] {
        if !invoke_taskbar_system_flyout(app, &live, new_primary, kind)
            || !surface.system_flyout.borrow().as_ref().is_some_and(|(open, _)| *open == kind)
            || live[0].system_flyout.borrow().is_some()
            || !invoke_taskbar_system_flyout(app, &live, old_primary, kind)
            || surface.system_flyout.borrow().is_some()
            || live[0].system_flyout.borrow().is_some()
        {
            return Err("system flyout did not open on the new primary display and close on the same display");
        }
    }
    trace_action("taskbar:system-flyout-primary-switch-verified");
    trace_action("taskbar:detached-launcher-verification-complete");
    trace_action("taskbar:monitor-discovery-verification-complete");
    Ok(())
}

impl TaskbarAutoHideRuntime {
    fn current_monitor(&self) -> Option<MonitorRecord> {
        current_taskbar_monitor(&self.monitor)
    }

    fn needs_reconciliation(&self, requested: bool) -> bool {
        requested
            || *self.enabled.borrow()
            || *self.state.borrow() != AutoHideState::Visible
            || self.fast_enabled.load(Ordering::Acquire)
    }
}

fn stop_taskbar_reveal_worker(
    stop: &AtomicBool,
    worker: &RefCell<Option<std::thread::JoinHandle<()>>>,
) {
    stop.store(true, Ordering::Release);
    if let Some(worker) = worker.borrow_mut().take() {
        worker.thread().unpark();
        let _ = worker.join();
    }
}

fn current_taskbar_monitor(monitor: &Mutex<Option<MonitorRecord>>) -> Option<MonitorRecord> {
    monitor.lock().ok()?.clone()
}

fn reconcile_taskbar_auto_hide(
    runtime: &TaskbarAutoHideRuntime,
    shell: bool,
    taskbar_settings: &settings_store::TaskbarSettings,
    attention_hold: bool,
    context_open: bool,
    settings_open: bool,
    leases: &Rc<RefCell<Vec<ControlledShellCapability>>>,
    view: &TaskbarView,
    window: &mut gpui::Window,
    epoch: Instant,
) {
    let Some(monitor) = runtime.current_monitor() else {
        return;
    };
    let edge = TaskbarEdge::from_top(runtime.top_edge.load(Ordering::Acquire));
    let taskbar_height = taskbar_physical_geometry_at(&monitor, shell, taskbar_settings.rows, edge).height;
    let Some(endpoints) = taskbar_auto_hide_endpoints(&monitor, shell, taskbar_height, edge) else {
        return;
    };
    let cursor = physical_cursor_position()
        .ok()
        .map(|(x, y)| taskbar_ui::PhysicalPoint { x, y });
    if cursor.is_none() {
        trace_action("taskbar:auto-hide-cursor-unavailable");
    }
    let enabled = taskbar_settings.auto_hide;
    runtime
        .fast_rows
        .store(u64::from(taskbar_settings.rows), Ordering::Release);
    runtime.fast_enabled.store(enabled, Ordering::Release);
    if *runtime.state.borrow() == AutoHideState::Hidden
        && !runtime.fast_hidden.load(Ordering::Acquire)
    {
        *runtime.state.borrow_mut() = AutoHideState::Visible;
    }
    let was_enabled = *runtime.enabled.borrow();
    let transition_pending = was_enabled != enabled;
    let view_attention = view
        .overlays
        .values()
        .any(|overlay| overlay.attention || overlay.attention_phase_on || overlay.attention_steady);
    let visibility_hold = (runtime.visibility_hold)()
        || context_open
        || settings_open
        || view
            .keyboard_focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window))
        || attention_hold
        || view_attention
        || owned_taskbar_resize_active()
        || transition_pending;
    let prior = *runtime.state.borrow();
    let (next, effect) = reduce_auto_hide(
        prior,
        AutoHideInput {
            enabled,
            now_ms: epoch.elapsed().as_millis() as u64,
            pointer: cursor,
            visibility_hold,
            endpoints,
        },
    );
    let applied = match effect {
        AutoHideEffect::Show => hwnd(window).is_ok_and(|raw| {
            set_owned_taskbar_auto_hide_clip(raw, false).is_ok()
                && move_owned_taskbar_client(
                    raw,
                    endpoints.visible.left,
                    endpoints.visible.top,
                    endpoints.visible.width(),
                    endpoints.visible.height(),
                )
                .is_ok()
        }),
        AutoHideEffect::Hide => {
            hwnd(window).is_ok_and(|raw| set_owned_taskbar_edge_clip(raw, true, edge).is_ok())
        }
        AutoHideEffect::NoChange => true,
    };
    if applied {
        *runtime.state.borrow_mut() = next;
        if effect == AutoHideEffect::Show {
            runtime.fast_hidden.store(false, Ordering::Release);
        } else if effect == AutoHideEffect::Hide {
            runtime.fast_hidden.store(true, Ordering::Release);
            if let Some(worker) = runtime.reveal_worker.borrow().as_ref() {
                worker.thread().unpark();
            }
        }
        if effect == AutoHideEffect::Show {
            trace_action("taskbar:auto-hide-shown");
        } else if effect == AutoHideEffect::Hide {
            trace_action("taskbar:auto-hide-hidden");
        }
    } else {
        trace_action("taskbar:auto-hide-endpoint-rejected");
    }

    if was_enabled == enabled {
        return;
    }
    let mut transition_ok = !shell;
    if shell {
        if let Ok(raw) = hwnd(window) {
            let mut leases = leases.borrow_mut();
            if let Some(lease) = leases.iter_mut().find(|lease| lease.owns_window(raw)) {
                transition_ok = if enabled {
                    match lease.remove_appbar() {
                        Ok(_) => {
                            trace_action("taskbar:auto-hide-appbar-removed");
                            true
                        }
                        Err(_) => {
                            trace_action("taskbar:auto-hide-appbar-remove-rejected");
                            false
                        }
                    }
                } else {
                    match lease.register_appbar() {
                        Err(_) => {
                            trace_action("taskbar:auto-hide-owned-workarea-restored");
                            true
                        }
                        Ok(())
                            if lease
                                .reserve_taskbar_edge(
                                    ScreenRect {
                                        left: monitor.bounds.left,
                                        top: monitor.bounds.top,
                                        right: monitor.bounds.right,
                                        bottom: monitor.bounds.bottom,
                                    },
                                    taskbar_height,
                                    edge,
                                )
                                .is_ok() =>
                        {
                            trace_action("taskbar:auto-hide-appbar-restored");
                            true
                        }
                        Ok(()) => {
                            let _ = lease.remove_appbar();
                            trace_action("taskbar:auto-hide-appbar-restore-rejected");
                            false
                        }
                    }
                };
            } else {
                trace_action("taskbar:auto-hide-lease-missing");
            }
        } else {
            trace_action("taskbar:auto-hide-hwnd-rejected");
        }
    }
    if transition_ok {
        *runtime.enabled.borrow_mut() = enabled;
    }
}

fn taskbar_screen_edge(monitor: &MonitorRecord, shell: bool, edge: TaskbarEdge) -> i32 {
    let area = if shell { &monitor.bounds } else { &monitor.work_area };
    match edge {
        TaskbarEdge::Bottom => area.bottom,
        TaskbarEdge::Top => area.top,
    }
}

fn taskbar_auto_hide_endpoints(
    monitor: &MonitorRecord,
    shell: bool,
    height: i32,
    edge: TaskbarEdge,
) -> Option<taskbar_ui::AutoHideEndpoints> {
    auto_hide_endpoints_for_edge(
        monitor.bounds.left,
        monitor.bounds.right,
        taskbar_screen_edge(monitor, shell, edge),
        height,
        edge,
    )
}

fn taskbar_physical_geometry_at(
    monitor: &MonitorRecord,
    shell: bool,
    rows: u8,
    edge: TaskbarEdge,
) -> TaskbarPhysicalGeometry {
    let scale = monitor.dpi_x as f32 / 96.0;
    let height = (WindowsGuiMetrics::taskbar_height(rows) * scale).round() as i32;
    let anchor = taskbar_screen_edge(monitor, shell, edge);
    let top = match edge {
        TaskbarEdge::Bottom => anchor - height,
        TaskbarEdge::Top => anchor,
    };
    TaskbarPhysicalGeometry {
        left: monitor.bounds.left,
        top,
        width: monitor.bounds.right - monitor.bounds.left,
        height,
        bottom: top + height,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttachedTaskbarMonitor {
    monitor: MonitorRecord,
    placement: Option<TaskbarPhysicalGeometry>,
    edge: TaskbarEdge,
}

fn taskbar_geometry_updates(
    monitors: &[MonitorRecord],
    taskbar_monitors: &[String],
    applied_geometries: &mut [Option<TaskbarPhysicalGeometry>],
    shell: bool,
    rows: u8,
    edge: TaskbarEdge,
) -> Vec<Option<AttachedTaskbarMonitor>> {
    taskbar_monitors
        .iter()
        .zip(applied_geometries)
        .map(|(device_name, applied)| {
            let Some(monitor) = monitors
                .iter()
                .find(|monitor| monitor.device_name == *device_name)
            else {
                *applied = None;
                return None;
            };
            let geometry = taskbar_physical_geometry_at(monitor, shell, rows, edge);
            Some(AttachedTaskbarMonitor {
                monitor: monitor.clone(),
                placement: (Some(geometry) != *applied).then_some(geometry),
                edge,
            })
        })
        .collect()
}

fn apply_taskbar_monitor_update(
    runtime: &TaskbarAutoHideRuntime,
    raw: isize,
    attached: Option<&AttachedTaskbarMonitor>,
    applied: &mut Option<TaskbarPhysicalGeometry>,
    leases: &mut [ControlledShellCapability],
    settings: &TaskbarSettings,
) -> Result<(), String> {
    let Some(attached) = attached else {
        *runtime.monitor.lock().map_err(|_| "taskbar-monitor-lock")? = None;
        if let Some(lease) = leases.iter_mut().find(|lease| lease.owns_window(raw))
            && lease.appbar_registered()
        {
            runtime.restore_appbar.set(true);
            lease.remove_appbar()?;
        }
        return Ok(());
    };

    if let Some(geometry) = attached.placement {
        let moved = move_owned_taskbar_client(
            raw,
            geometry.left,
            geometry.top,
            geometry.width,
            geometry.height,
        )?;
        let top = attached.edge == TaskbarEdge::Top;
        let edge_changed = top != runtime.top_edge.load(Ordering::Acquire);
        if runtime.current_monitor().is_none() || edge_changed {
            set_owned_taskbar_dock(raw, !settings.locked, attached.edge)?;
            set_owned_taskbar_auto_hide_clip(raw, false)?;
            *runtime.state.borrow_mut() = AutoHideState::Visible;
            runtime.fast_hidden.store(false, Ordering::Release);
            let resume_appbar = runtime.restore_appbar.replace(false);
            if !settings.auto_hide
                && let Some(lease) = leases.iter_mut().find(|lease| lease.owns_window(raw))
                && (resume_appbar || lease.appbar_registered())
            {
                let bounds = &attached.monitor.bounds;
                if lease
                    .register_appbar()
                    .and_then(|()| {
                        lease.reserve_taskbar_edge(
                            ScreenRect {
                                left: bounds.left,
                                top: bounds.top,
                                right: bounds.right,
                                bottom: bounds.bottom,
                            },
                            geometry.height,
                            attached.edge,
                        )
                    })
                    .is_err()
                {
                    let _ = lease.remove_appbar();
                    trace_action("taskbar:reattached-appbar-unavailable");
                }
            }
            runtime.top_edge.store(top, Ordering::Release);
        } else if moved
            && !settings.auto_hide
            && let Some(lease) = leases.iter_mut().find(|lease| lease.owns_window(raw))
            && lease.appbar_registered()
        {
            // The space kept free still describes the old place, for example the
            // previous screen resolution.
            let bounds = &attached.monitor.bounds;
            if lease
                .reserve_taskbar_edge(
                    ScreenRect {
                        left: bounds.left,
                        top: bounds.top,
                        right: bounds.right,
                        bottom: bounds.bottom,
                    },
                    geometry.height,
                    attached.edge,
                )
                .is_err()
            {
                trace_action("taskbar:moved-appbar-rejected");
            }
        }
        *applied = Some(geometry);
        if moved {
            trace_action("taskbar:monitor-geometry-reconciled");
        }
    }
    *runtime.monitor.lock().map_err(|_| "taskbar-monitor-lock")? = Some(attached.monitor.clone());
    Ok(())
}

/// True when the space Windows keeps free does not end at the taskbar, so
/// maximized windows would leave a gap or run underneath it.
fn work_area_misses_taskbar(
    monitor: &MonitorRecord,
    geometry: TaskbarPhysicalGeometry,
    edge: TaskbarEdge,
) -> bool {
    match edge {
        TaskbarEdge::Bottom => monitor.work_area.bottom != geometry.top,
        TaskbarEdge::Top => monitor.work_area.top != geometry.bottom,
    }
}

fn taskbar_uses_monitor_bounds(
    shell: bool,
    explorer_shell_present: impl FnOnce() -> Result<bool, &'static str>,
) -> bool {
    shell || match explorer_shell_present() {
        Ok(present) => !present,
        Err(error) => {
            report_error("taskbar:explorer-presence", error);
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StartWindowGeometry {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StartWindowSize {
    width: f32,
    height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StartWindowSizeLimits {
    minimum: StartWindowSize,
    maximum: StartWindowSize,
}

const START_MIN_WIDTH: f32 = 420.0;
const START_MIN_HEIGHT: f32 = 360.0;

fn reflect_monitor_for_top_edge(monitor: &MonitorRecord) -> MonitorRecord {
    let mut reflected = monitor.clone();
    for area in [&mut reflected.bounds, &mut reflected.work_area] {
        (area.top, area.bottom) = (-area.bottom, -area.top);
    }
    reflected
}

// Use the existing bottom-edge layout in reflected screen coordinates, then
// reflect the window back. Horizontal placement and DPI stay unchanged.
fn options_at_taskbar_edge(
    monitor: &MonitorRecord,
    edge: TaskbarEdge,
    options: impl FnOnce(&MonitorRecord) -> WindowOptions,
) -> WindowOptions {
    if edge == TaskbarEdge::Bottom {
        return options(monitor);
    }
    let mut placed = options(&reflect_monitor_for_top_edge(monitor));
    if let Some(WindowBounds::Windowed(bounds)) = &mut placed.window_bounds {
        bounds.origin.y = px(-bounds.origin.y.as_f32() - bounds.size.height.as_f32());
    }
    placed
}

fn start_window_size_limits(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
) -> StartWindowSizeLimits {
    let scale = monitor.dpi_x as f32 / 96.0;
    let monitor_width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let taskbar_bottom = if shell {
        monitor.bounds.bottom as f32 / scale
    } else {
        monitor.work_area.bottom as f32 / scale
    };
    let start_bottom = (taskbar_bottom
        - WindowsGuiMetrics::taskbar_height(taskbar_rows)
        - WindowsGuiMetrics::START_TASKBAR_GAP)
        .max(work_top + 1.0);
    let maximum = StartWindowSize {
        width: (monitor_width - WindowsGuiMetrics::START_HORIZONTAL_MARGIN * 2.0).max(1.0),
        height: (start_bottom - work_top).max(1.0),
    };
    StartWindowSizeLimits {
        minimum: StartWindowSize {
            width: START_MIN_WIDTH.min(maximum.width),
            height: START_MIN_HEIGHT.min(maximum.height),
        },
        maximum,
    }
}

fn normalized_start_window_size(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    requested_width: Option<u16>,
    requested_height: Option<u16>,
) -> StartWindowSize {
    let limits = start_window_size_limits(monitor, shell, taskbar_rows);
    StartWindowSize {
        width: requested_width
            .map_or(WindowsGuiMetrics::START_DEFAULT_WIDTH, f32::from)
            .clamp(limits.minimum.width, limits.maximum.width),
        height: requested_height
            .map_or(WindowsGuiMetrics::START_DEFAULT_HEIGHT, f32::from)
            .clamp(limits.minimum.height, limits.maximum.height),
    }
}

fn start_window_geometry_with_size(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    alignment: TaskbarAlignment,
    requested_width: Option<u16>,
    requested_height: Option<u16>,
) -> StartWindowGeometry {
    let size = normalized_start_window_size(
        monitor,
        shell,
        taskbar_rows,
        requested_width,
        requested_height,
    );
    let scale = monitor.dpi_x as f32 / 96.0;
    let monitor_width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale;
    let work_left = monitor.work_area.left as f32 / scale;
    let work_right = monitor.work_area.right as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let taskbar_bottom = if shell {
        monitor.bounds.bottom as f32 / scale
    } else {
        monitor.work_area.bottom as f32 / scale
    };
    let start_bottom = (taskbar_bottom
        - WindowsGuiMetrics::taskbar_height(taskbar_rows)
        - WindowsGuiMetrics::START_TASKBAR_GAP)
        .max(work_top + 1.0);
    let centered_left = work_left + (monitor_width - size.width).max(0.0) / 2.0;
    let desired_left = match alignment {
        TaskbarAlignment::Left => work_left + WindowsGuiMetrics::START_HORIZONTAL_MARGIN,
        TaskbarAlignment::Center => centered_left,
    };
    let maximum_left = (work_right - size.width).max(work_left);
    StartWindowGeometry {
        left: desired_left.clamp(work_left, maximum_left),
        top: (start_bottom - size.height).max(work_top),
        width: size.width,
        height: size.height,
    }
}

#[allow(dead_code)]
fn start_window_geometry(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    alignment: TaskbarAlignment,
) -> StartWindowGeometry {
    start_window_geometry_with_size(monitor, shell, taskbar_rows, alignment, None, None)
}

fn start_options(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    alignment: TaskbarAlignment,
    requested_width: Option<u16>,
    requested_height: Option<u16>,
) -> WindowOptions {
    let geometry = start_window_geometry_with_size(
        monitor,
        shell,
        taskbar_rows,
        alignment,
        requested_width,
        requested_height,
    );
    let limits = start_window_size_limits(monitor, shell, taskbar_rows);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(geometry.left), px(geometry.top)),
            size: size(px(geometry.width), px(geometry.height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: true,
        is_minimizable: false,
        window_min_size: Some(size(px(limits.minimum.width), px(limits.minimum.height))),
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewOpenSource {
    Hover,
    Click,
}

impl PreviewOpenSource {
    const fn activates_window(self) -> bool {
        matches!(self, Self::Click)
    }

    const fn assigns_keyboard_focus(self) -> bool {
        matches!(self, Self::Click)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TaskFlyoutGeometry {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

fn task_flyout_geometry(
    monitor: &MonitorRecord,
    card_widths: &[u16],
    anchor_physical_x: Option<i32>,
    owned_shell: bool,
    taskbar_rows: u8,
) -> TaskFlyoutGeometry {
    const WINDOW_SHADOW_INSET: f32 = 8.0;
    let scale = monitor.dpi_x.max(96) as f32 / 96.0;
    let work_left = monitor.bounds.left as f32 / scale;
    let work_right = monitor.bounds.right as f32 / scale;
    let work_top = monitor.bounds.top as f32 / scale;
    let taskbar_bottom = if owned_shell {
        monitor.bounds.bottom
    } else {
        monitor.work_area.bottom
    } as f32
        / scale;
    let taskbar_top = taskbar_bottom - WindowsGuiMetrics::taskbar_height(taskbar_rows);
    let popup_bottom = (taskbar_top - WindowsGuiMetrics::POPUP_GAP).max(work_top + 1.0);
    let available_width = (work_right - work_left).max(1.0);
    let available_height = (popup_bottom - work_top).max(1.0);
    let inset_x = WINDOW_SHADOW_INSET.min(((available_width - 1.0) / 2.0).max(0.0));
    let inset_y = WINDOW_SHADOW_INSET.min(((available_height - 1.0) / 2.0).max(0.0));
    let card_count = card_widths.len().clamp(1, 4);
    let requested_width = card_widths
        .iter()
        .take(4)
        .map(|width| f32::from(*width))
        .sum::<f32>()
        + 16.0
        + 8.0 * card_count.saturating_sub(1) as f32;
    let width = requested_width.min((available_width - inset_x * 2.0).max(1.0));
    let height = 260.0_f32.min((available_height - inset_y).max(1.0));
    let fallback_anchor = work_left + available_width / 2.0;
    let anchor = anchor_physical_x
        .map(|x| x as f32 / scale)
        .unwrap_or(fallback_anchor);
    let left = (anchor - width / 2.0).clamp(
        work_left + inset_x,
        (work_right - inset_x - width).max(work_left + inset_x),
    );
    TaskFlyoutGeometry {
        left,
        top: (popup_bottom - height).max(work_top),
        width,
        height,
    }
}

fn task_flyout_options(
    monitor: &MonitorRecord,
    cards: &[PreviewCard],
    anchor_physical_x: Option<i32>,
    owned_shell: bool,
    taskbar_rows: u8,
    source: PreviewOpenSource,
) -> WindowOptions {
    let card_widths = cards
        .iter()
        .map(|card| card.preview_width)
        .collect::<Vec<_>>();
    let geometry = task_flyout_geometry(
        monitor,
        &card_widths,
        anchor_physical_x,
        owned_shell,
        taskbar_rows,
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(geometry.left), px(geometry.top)),
            size: size(px(geometry.width), px(geometry.height)),
        })),
        titlebar: None,
        focus: source.assigns_keyboard_focus(),
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SystemFlyoutGeometry {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// Height of the volume flyout: the volume controls plus one titled list for each kind of
/// audio device that has something to choose from. Long lists scroll instead of growing.
fn volume_flyout_height((outputs, inputs): (usize, usize)) -> f32 {
    const CONTROLS: f32 = 184.0;
    const SECTION_TITLE: f32 = 30.0;
    const DEVICE_ROW: f32 = 40.0;
    const MAX_VISIBLE_ROWS: usize = 8;
    let sections = usize::from(outputs > 0) + usize::from(inputs > 0);
    if sections == 0 {
        return CONTROLS;
    }
    CONTROLS
        + 12.0
        + sections as f32 * SECTION_TITLE
        + (outputs + inputs).min(MAX_VISIBLE_ROWS) as f32 * DEVICE_ROW
}

fn system_flyout_geometry(
    monitor: &MonitorRecord,
    shell: bool,
    kind: SystemFlyoutKind,
    input_profile_count: usize,
    audio_devices: (usize, usize),
    notification_count: usize,
    taskbar_rows: u8,
) -> SystemFlyoutGeometry {
    let scale = monitor.dpi_x as f32 / 96.0;
    let work_left = monitor.work_area.left as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let work_right = monitor.work_area.right as f32 / scale;
    let work_bottom = monitor.work_area.bottom as f32 / scale;
    let (preferred_width, preferred_height): (f32, f32) = match kind {
        SystemFlyoutKind::Input => (
            WindowsGuiMetrics::SYSTEM_FLYOUT_WIDTH,
            112.0 + input_profile_count.clamp(1, 6) as f32 * 56.0,
        ),
        SystemFlyoutKind::Volume => (
            WindowsGuiMetrics::SYSTEM_FLYOUT_WIDTH,
            volume_flyout_height(audio_devices),
        ),
        SystemFlyoutKind::NetworkPower => (WindowsGuiMetrics::SYSTEM_FLYOUT_WIDTH, 640.0),
        SystemFlyoutKind::Calendar => (
            WindowsGuiMetrics::CALENDAR_FLYOUT_WIDTH,
            if notification_count == 0 {
                520.0
            } else {
                720.0
            },
        ),
    };
    let gap = WindowsGuiMetrics::POPUP_GAP;
    let taskbar_height = WindowsGuiMetrics::taskbar_height(taskbar_rows);
    let usable_width = (work_right - work_left - gap * 2.0).max(1.0);
    let taskbar_bottom = if shell {
        monitor.bounds.bottom as f32 / scale
    } else {
        work_bottom
    };
    let popup_bottom = (taskbar_bottom - taskbar_height - gap).max(work_top + 1.0);
    let usable_height = (popup_bottom - work_top).max(1.0);
    let width = preferred_width.min(usable_width);
    let height = preferred_height.min(usable_height);
    SystemFlyoutGeometry {
        left: (work_right - gap - width).max(work_left),
        top: (popup_bottom - height).max(work_top),
        width,
        height,
    }
}

fn system_flyout_options(
    monitor: &MonitorRecord,
    shell: bool,
    kind: SystemFlyoutKind,
    input_profile_count: usize,
    audio_devices: (usize, usize),
    notification_count: usize,
    taskbar_rows: u8,
) -> WindowOptions {
    let geometry = system_flyout_geometry(
        monitor,
        shell,
        kind,
        input_profile_count,
        audio_devices,
        notification_count,
        taskbar_rows,
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(geometry.left), px(geometry.top)),
            size: size(px(geometry.width), px(geometry.height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct NotificationOverflowBounds {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

fn notification_overflow_bounds(
    monitor: &MonitorRecord,
    shell: bool,
    icon_count: usize,
    taskbar_rows: u8,
) -> NotificationOverflowBounds {
    let scale = monitor.dpi_x as f32 / 96.0;
    let logical_width = WindowsGuiMetrics::NOTIFICATION_OVERFLOW_WIDTH;
    let rows = WindowsGuiMetrics::overflow_rows(icon_count).min(6) as f32;
    let logical_height = WindowsGuiMetrics::NOTIFICATION_OVERFLOW_PADDING * 2.0
        + rows * WindowsGuiMetrics::NOTIFICATION_OVERFLOW_CELL;
    let work_left = monitor.work_area.left as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let work_right = monitor.work_area.right as f32 / scale;
    let work_bottom = monitor.work_area.bottom as f32 / scale;
    let taskbar_height = WindowsGuiMetrics::taskbar_height(taskbar_rows);
    let taskbar_bottom = if shell {
        monitor.bounds.bottom as f32 / scale
    } else {
        work_bottom
    };
    let bottom = taskbar_bottom - taskbar_height - WindowsGuiMetrics::POPUP_GAP;
    let width = logical_width.min(work_right - work_left);
    let height = logical_height.min((bottom - work_top).max(1.0));
    let right = work_right - WindowsGuiMetrics::POPUP_EDGE_MARGIN;
    NotificationOverflowBounds {
        left: (right - width).max(work_left),
        top: (bottom - height).max(work_top),
        width,
        height,
    }
}

fn notification_overflow_options(
    monitor: &MonitorRecord,
    shell: bool,
    icon_count: usize,
    taskbar_rows: u8,
) -> WindowOptions {
    let bounds = notification_overflow_bounds(monitor, shell, icon_count, taskbar_rows);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(bounds.left), px(bounds.top)),
            size: size(px(bounds.width), px(bounds.height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct JumpListGeometry {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

fn jump_list_geometry(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    anchor_physical_x: Option<i32>,
    entry_count: usize,
    group_count: usize,
) -> JumpListGeometry {
    let scale = monitor.dpi_x as f32 / 96.0;
    let work_left = monitor.work_area.left as f32 / scale;
    let work_right = monitor.work_area.right as f32 / scale;
    let work_top = monitor.work_area.top as f32 / scale;
    let taskbar_bottom = if shell {
        monitor.bounds.bottom as f32 / scale
    } else {
        monitor.work_area.bottom as f32 / scale
    };
    let popup_bottom = taskbar_bottom
        - WindowsGuiMetrics::taskbar_height(taskbar_rows)
        - WindowsGuiMetrics::POPUP_GAP;
    let width = WindowsGuiMetrics::PREVIEW_WIDTH
        .min((work_right - work_left - WindowsGuiMetrics::POPUP_EDGE_MARGIN * 2.0).max(1.0));
    let entries = entry_count.max(1) as f32;
    let gaps = entry_count.saturating_sub(1) as f32 * 2.0;
    let separators = group_count.saturating_sub(1) as f32;
    let headings = group_count.max(1) as f32 * 24.0;
    let preferred_height = (8.0 + headings + entries * 32.0 + gaps + separators).min(480.0);
    let height = preferred_height.min((popup_bottom - work_top).max(1.0));
    let fallback_anchor = work_left + (work_right - work_left) / 2.0;
    let anchor = anchor_physical_x
        .map(|x| x as f32 / scale)
        .unwrap_or(fallback_anchor);
    let left = (anchor - width / 2.0).clamp(
        work_left + WindowsGuiMetrics::POPUP_EDGE_MARGIN,
        (work_right - WindowsGuiMetrics::POPUP_EDGE_MARGIN - width)
            .max(work_left + WindowsGuiMetrics::POPUP_EDGE_MARGIN),
    );
    JumpListGeometry {
        left,
        top: (popup_bottom - height).max(work_top),
        width,
        height,
    }
}

fn jump_list_options(
    monitor: &MonitorRecord,
    shell: bool,
    taskbar_rows: u8,
    anchor_physical_x: Option<i32>,
    entry_count: usize,
    group_count: usize,
) -> WindowOptions {
    let geometry = jump_list_geometry(
        monitor,
        shell,
        taskbar_rows,
        anchor_physical_x,
        entry_count,
        group_count,
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(geometry.left), px(geometry.top)),
            size: size(px(geometry.width), px(geometry.height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn taskbar_context_options(
    monitor: &MonitorRecord,
    shell: bool,
    rows: u8,
    anchor: gpui::Point<gpui::Pixels>,
) -> WindowOptions {
    let (left, top, width, height) = taskbar_context_placement(monitor, shell, rows, anchor);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn system_control_context_options(
    monitor: &MonitorRecord,
    shell: bool,
    rows: u8,
    anchor: gpui::Point<gpui::Pixels>,
    kind: SystemControlContextKind,
) -> WindowOptions {
    let scale = monitor.dpi_x as f32 / 96.0;
    let width = WindowsGuiMetrics::SYSTEM_CONTEXT_WIDTH;
    let height = match kind {
        SystemControlContextKind::Input => {
            WindowsGuiMetrics::CONTEXT_PADDING * 2.0 + WindowsGuiMetrics::CONTEXT_ROW_HEIGHT
        }
        SystemControlContextKind::Volume => {
            WindowsGuiMetrics::CONTEXT_PADDING * 2.0 + WindowsGuiMetrics::CONTEXT_ROW_HEIGHT * 2.0
        }
    };
    let monitor_left = monitor.bounds.left as f32 / scale;
    let monitor_right = monitor.bounds.right as f32 / scale;
    let monitor_top = monitor.bounds.top as f32 / scale;
    let taskbar_bottom = if shell {
        monitor.bounds.bottom
    } else {
        monitor.work_area.bottom
    } as f32
        / scale;
    let taskbar_top = taskbar_bottom - WindowsGuiMetrics::taskbar_height(rows);
    let left = (monitor_left + anchor.x.as_f32() - width / 2.0)
        .clamp(monitor_left, (monitor_right - width).max(monitor_left));
    let top = (taskbar_top - height - WindowsGuiMetrics::POPUP_GAP).max(monitor_top);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn taskbar_context_placement(
    monitor: &MonitorRecord,
    shell: bool,
    rows: u8,
    anchor: gpui::Point<gpui::Pixels>,
) -> (f32, f32, f32, f32) {
    let scale = monitor.dpi_x as f32 / 96.0;
    let width = WindowsGuiMetrics::TASKBAR_CONTEXT_WIDTH;
    let height = WindowsGuiMetrics::TASKBAR_CONTEXT_HEIGHT;
    let monitor_left = monitor.bounds.left as f32 / scale;
    let monitor_right = monitor.bounds.right as f32 / scale;
    let monitor_top = monitor.bounds.top as f32 / scale;
    let taskbar_bottom = if shell {
        monitor.bounds.bottom
    } else {
        monitor.work_area.bottom
    } as f32
        / scale;
    let taskbar_top = taskbar_bottom - WindowsGuiMetrics::taskbar_height(rows);
    let left = (monitor_left + anchor.x.as_f32() - width / 2.0)
        .clamp(monitor_left, (monitor_right - width).max(monitor_left));
    let top = (taskbar_top - height - WindowsGuiMetrics::POPUP_GAP).max(monitor_top);
    (left, top, width, height)
}

fn system_performance_options(monitor: &MonitorRecord, catalog: Catalog) -> WindowOptions {
    let scale = monitor.dpi_x as f32 / 96.0;
    let work = &monitor.work_area;
    let work_width = (work.right - work.left) as f32 / scale;
    let work_height = (work.bottom - work.top) as f32 / scale;
    let width = work_width.clamp(1.0, 650.0);
    let height = work_height.clamp(1.0, 500.0);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(
                px(work.left as f32 / scale + (work_width - width) / 2.0),
                px(work.top as f32 / scale + (work_height - height) / 2.0),
            ),
            size: size(px(width), px(height)),
        })),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some(catalog.t("desktop-performance-title").into()),
            ..Default::default()
        }),
        window_background: WindowBackgroundAppearance::Opaque,
        is_minimizable: false,
        ..Default::default()
    }
}

fn open_system_performance(
    app: &mut App,
    slot: &RefCell<Option<gpui::WindowHandle<SystemPerformanceView>>>,
    monitor: &MonitorRecord,
    catalog: Catalog,
    visible: bool,
) {
    let existing = *slot.borrow();
    if let Some(existing) = existing
        && existing.update(app, |_, window, _| {
            if visible {
                window.activate_window();
            }
        }).is_ok()
    {
        return;
    }
    *slot.borrow_mut() = None;
    let mut options = system_performance_options(monitor, catalog);
    options.show = visible;
    options.focus = visible;
    match app.open_window(options, move |_, cx| {
        let open_disk_root = Arc::new(|path: &Path| {
            launch_superexplorer_with(|resolved| explorer_bridge::build_folder_launch(resolved, path))
        });
        cx.new(|cx| SystemPerformanceView::new(catalog, open_disk_root, cx))
    }) {
        Ok(window) => {
            *slot.borrow_mut() = Some(window);
            trace_action("performance:opened");
        }
        Err(error) => report_error("performance:open", error),
    }
}

fn taskbar_settings_options(monitor: &MonitorRecord) -> WindowOptions {
    let (left, top, width, height) = taskbar_settings_placement(monitor);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(left), px(top)),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: true,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn taskbar_settings_placement(monitor: &MonitorRecord) -> (f32, f32, f32, f32) {
    let scale = (monitor.dpi_x.max(96)) as f32 / 96.0;
    let available_width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale;
    let available_height = (monitor.work_area.bottom - monitor.work_area.top) as f32 / scale;
    let bounded = |available: f32, minimum: f32, preferred: f32| {
        if available >= minimum {
            available.min(preferred).max(minimum)
        } else {
            available.max(1.0)
        }
    };
    let width = bounded(available_width, 640.0, 1100.0);
    let height = bounded(available_height, 480.0, 860.0);
    let left = monitor.work_area.left as f32 / scale + (available_width - width) / 2.0;
    let top = monitor.work_area.top as f32 / scale + (available_height - height) / 2.0;
    (left, top, width, height)
}

fn task_view_options(monitor: &MonitorRecord) -> WindowOptions {
    let scale = monitor.dpi_x as f32 / 96.0;
    let width = (monitor.work_area.right - monitor.work_area.left) as f32 / scale;
    let height = (monitor.work_area.bottom - monitor.work_area.top) as f32 / scale;
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(
                px(monitor.work_area.left as f32 / scale),
                px(monitor.work_area.top as f32 / scale),
            ),
            size: size(px(width), px(height)),
        })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

fn task_view_observes_membership(window: &OwnedTaskWindow, observed: VirtualDesktopMembership) -> bool {
    // A shell-cloaked window can identify another desktop. A hidden app on the
    // current desktop does not belong in the window list.
    observed.desktop_id != 0
        && (!observed.on_current_desktop || (window.visible && !window.cloaked))
}

fn observed_task_view_model(catalog: Catalog) -> TaskViewModel {
    use platform_win::common::virtual_desktop::{VirtualDesktopCapabilities, VirtualDesktopObserver};
    let Ok(observer) = VirtualDesktopObserver::connect() else {
        return TaskViewModel::new(VirtualDesktopCapabilities::UNAVAILABLE);
    };
    let Ok(windows) = snapshot_task_windows() else {
        return TaskViewModel::new(VirtualDesktopCapabilities::UNAVAILABLE);
    };
    let mut model = TaskViewModel::new(observer.capabilities());
    let mut membership = BTreeMap::new();
    let mut titles = BTreeMap::new();
    let mut current_candidates = BTreeSet::new();
    for window in windows.into_iter().filter(|window| {
        (window.visible || window.cloaked)
            && !window.tool_window
            && !window.owned_transient
            && !window.title.trim().is_empty()
    }) {
        let Ok(observed) = observer.membership(window.hwnd_identity) else {
            continue;
        };
        if !task_view_observes_membership(&window, observed) {
            continue;
        }
        let Ok(window_id) = shell_core::WindowId::new(window.window_identity) else {
            continue;
        };
        if observed.on_current_desktop {
            current_candidates.insert(observed.desktop_id);
        }
        titles.insert(window_id.clone(), window.title);
        membership
            .entry(observed.desktop_id)
            .or_insert_with(Vec::new)
            .push(window_id);
    }
    // Pinned windows may report current membership while their home desktop is different.
    let current = if current_candidates.len() == 1 {
        current_candidates.first().copied()
    } else {
        None
    };
    model.observed_membership(membership, titles, current, catalog);
    model
}

fn unavailable_status<T>() -> ProviderState<T> {
    ProviderState::Unavailable("system-status-host-not-ready")
}

fn same_taskbar_status(
    before: Option<&SystemStatusSnapshot>,
    after: Option<&SystemStatusSnapshot>,
) -> bool {
    let (Some(before), Some(after)) = (before, after) else {
        return before.is_none() && after.is_none();
    };
    let same_clock = match (&before.clock, &after.clock) {
        (StatusAvailability::Available(before), StatusAvailability::Available(after)) => {
            before.locale == after.locale && before.time_zone == after.time_zone
        }
        (before, after) => before == after,
    };
    same_clock
        && before.network == after.network
        && before.audio == after.audio
        && before.power == after.power
        && before.input == after.input
}

fn status(snapshot: Option<&SystemStatusSnapshot>) -> StatusRegion {
    status_at(
        snapshot,
        platform_win::common::taskbar_status::local_date_time(),
    )
}

struct TaskbarClock {
    local: LocalDateTime,
    next_sample: Instant,
}

impl TaskbarClock {
    fn refresh(
        &mut self,
        now: Instant,
        resync: bool,
        read: impl FnOnce() -> (LocalDateTime, Duration),
    ) -> bool {
        if !resync && now < self.next_sample {
            return false;
        }
        let (local, until_next_second) = read();
        self.next_sample = now + until_next_second;
        let changed = self.local != local;
        self.local = local;
        changed
    }
}

fn status_at(snapshot: Option<&SystemStatusSnapshot>, local: LocalDateTime) -> StatusRegion {
    let network = snapshot.map_or_else(unavailable_status, |snapshot| match &snapshot.network {
        StatusAvailability::Available(network) => ProviderState::Available(if network.internet {
            format!("{} (Internet)", network.display_name)
        } else {
            network.display_name.clone()
        }),
        StatusAvailability::NotPresent => ProviderState::Unavailable("network-not-present"),
        StatusAvailability::Unavailable { .. } => unavailable_status(),
    });
    let (volume, muted) = snapshot.map_or_else(
        || (unavailable_status(), unavailable_status()),
        |snapshot| match &snapshot.audio {
            StatusAvailability::Available(audio) => (
                ProviderState::Available(audio.volume_percent),
                ProviderState::Available(audio.muted),
            ),
            StatusAvailability::NotPresent => (
                ProviderState::Unavailable("audio-not-present"),
                ProviderState::Unavailable("audio-not-present"),
            ),
            StatusAvailability::Unavailable { .. } => (unavailable_status(), unavailable_status()),
        },
    );
    let input_language =
        snapshot.map_or_else(unavailable_status, |snapshot| match &snapshot.input {
            StatusAvailability::Available(input) => input
                .profiles
                .iter()
                .find(|profile| profile.id == input.active_profile_id)
                .map_or_else(unavailable_status, |profile| {
                    ProviderState::Available(profile.language_tag.clone())
                }),
            StatusAvailability::NotPresent => ProviderState::Unavailable("input-not-present"),
            StatusAvailability::Unavailable { .. } => unavailable_status(),
        });
    let battery = snapshot.map_or_else(unavailable_status, |snapshot| match &snapshot.power {
        StatusAvailability::Available(power) => power.battery_percent.map_or(
            ProviderState::Unavailable("battery-not-present"),
            ProviderState::Available,
        ),
        StatusAvailability::NotPresent => ProviderState::Unavailable("battery-not-present"),
        StatusAvailability::Unavailable { .. } => unavailable_status(),
    });
    StatusRegion::new(
        TestClock {
            year: local.year,
            month: local.month,
            day: local.day,
            hour: local.hour,
            minute: local.minute,
            second: local.second,
        },
        live_desktop_catalog(),
        CoreStatus {
            network,
            volume,
            muted,
            input_language,
            battery,
            notifications: ProviderState::Unavailable("notification-provider-not-ready"),
        },
    )
}

fn system_status_command(action: SystemStatusAction) -> SystemStatusCommand {
    match action {
        SystemStatusAction::ActivateInputProfile(profile_id) => {
            SystemStatusCommand::ActivateInputProfile { profile_id }
        }
        SystemStatusAction::OpenLanguagePreferences => SystemStatusCommand::OpenLanguagePreferences,
        SystemStatusAction::SetVolume(volume_percent) => {
            SystemStatusCommand::SetVolume { volume_percent }
        }
        SystemStatusAction::SetMute(muted) => SystemStatusCommand::SetMute { muted },
        SystemStatusAction::SetDefaultAudioDevice(device_id) => {
            SystemStatusCommand::SetDefaultAudioDevice { device_id }
        }
        SystemStatusAction::RefreshWifi => SystemStatusCommand::RefreshWifi,
        SystemStatusAction::ConnectWifi {
            interface_id,
            profile_name,
        } => SystemStatusCommand::ConnectWifi {
            interface_id,
            profile_name,
        },
        SystemStatusAction::DisconnectWifi { interface_id } => {
            SystemStatusCommand::DisconnectWifi { interface_id }
        }
    }
}

fn adjacent_input_profile_id(snapshot: &SystemStatusSnapshot, direction: i32) -> Option<String> {
    let StatusAvailability::Available(input) = &snapshot.input else {
        return None;
    };
    if input.profiles.len() < 2 {
        return None;
    }
    let active = input
        .profiles
        .iter()
        .position(|profile| profile.id == input.active_profile_id)
        .unwrap_or(0);
    let count = input.profiles.len() as i32;
    let target = (active as i32 + direction).rem_euclid(count) as usize;
    input.profiles.get(target).map(|profile| profile.id.clone())
}

const SYSTEM_STATUS_COMMAND_MAX_ATTEMPTS: usize = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
struct SystemStatusCommandExecution {
    response: SystemStatusHostResponse,
    recovered_stale_generation: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SystemStatusCommandFailure {
    ProviderUnavailable,
    Transport(&'static str),
    InvalidResponse,
    ResyncTransport(&'static str),
    ResyncInvalidResponse,
    ResyncDidNotAdvance,
}

impl SystemStatusCommandFailure {
    fn message(&self) -> String {
        match self {
            Self::ProviderUnavailable => "system status provider is unavailable".into(),
            Self::Transport(reason) => format!("status command transport failed: {reason}"),
            Self::InvalidResponse => "status command returned an invalid response".into(),
            Self::ResyncTransport(reason) => {
                format!("status generation resynchronization failed: {reason}")
            }
            Self::ResyncInvalidResponse => {
                "status generation resynchronization returned an invalid response".into()
            }
            Self::ResyncDidNotAdvance => {
                "status generation resynchronization did not advance the host generation".into()
            }
        }
    }

    const fn provider_failed(&self) -> bool {
        matches!(self, Self::Transport(_) | Self::ResyncTransport(_))
    }
}

fn execute_system_status_command<R, N>(
    command: SystemStatusCommand,
    command_timeout: Duration,
    reconciler: &mut StatusReconciler,
    mut request: R,
    mut now_ms: N,
) -> Result<SystemStatusCommandExecution, SystemStatusCommandFailure>
where
    R: FnMut(&SystemStatusHostRequest, Duration) -> Result<SystemStatusHostResponse, &'static str>,
    N: FnMut() -> u64,
{
    let mut recovered_stale_generation = false;
    let mut command_host_generation = None;
    for attempt in 0..SYSTEM_STATUS_COMMAND_MAX_ATTEMPTS {
        let Some(expected_host_generation) = command_host_generation.or_else(|| {
            reconciler
                .snapshot()
                .map(|snapshot| snapshot.host_generation)
        }) else {
            return Err(SystemStatusCommandFailure::ProviderUnavailable);
        };
        let correlation_id = format!(
            "system-status-{}",
            NEXT_PROVIDER_REQUEST.fetch_add(1, Ordering::Relaxed)
        );
        let command_request = SystemStatusHostRequest::Command {
            request: SystemStatusCommandRequest {
                correlation_id,
                expected_host_generation,
                deadline_unix_ms: now_ms().saturating_add(command_timeout.as_millis() as u64),
                command: command.clone(),
            },
        };
        let response = request(
            &command_request,
            command_timeout + Duration::from_millis(250),
        )
        .map_err(SystemStatusCommandFailure::Transport)?;
        let SystemStatusHostResponse::Terminal(terminal) = &response else {
            return Err(SystemStatusCommandFailure::InvalidResponse);
        };
        if terminal.terminal == SystemStatusTerminalKind::StaleGeneration
            && attempt + 1 < SYSTEM_STATUS_COMMAND_MAX_ATTEMPTS
        {
            trace_action("status:command-stale-generation");
            let resync = request(
                &SystemStatusHostRequest::Snapshot,
                Duration::from_millis(500),
            )
            .map_err(SystemStatusCommandFailure::ResyncTransport)?;
            let SystemStatusHostResponse::Snapshot(snapshot) = &resync else {
                return Err(SystemStatusCommandFailure::ResyncInvalidResponse);
            };
            if snapshot.host_generation == expected_host_generation {
                return Err(SystemStatusCommandFailure::ResyncDidNotAdvance);
            }
            command_host_generation = Some(snapshot.host_generation);
            reconciler.apply(resync);
            recovered_stale_generation = true;
            trace_action("status:command-generation-resynchronized");
            trace_action("status:command-retrying");
            continue;
        }

        reconciler.apply(response.clone());
        match request(
            &SystemStatusHostRequest::Snapshot,
            Duration::from_millis(500),
        ) {
            Ok(snapshot @ SystemStatusHostResponse::Snapshot(_)) => {
                reconciler.apply(snapshot);
                trace_action("status:command-final-snapshot");
            }
            Ok(_) => trace_action("status:command-final-snapshot-invalid"),
            Err(_) => trace_action("status:command-final-snapshot-failed"),
        }
        return Ok(SystemStatusCommandExecution {
            response,
            recovered_stale_generation,
        });
    }
    unreachable!("the bounded command loop always returns on its final attempt")
}

fn apply_system_status_action(
    action: SystemStatusAction,
    app: &mut App,
    commands: &SystemStatusCommands,
    start_window: &Rc<RefCell<Option<gpui::WindowHandle<StartView>>>>,
) {
    if let SystemStatusAction::ActivateInputProfile(profile_id) = &action {
        match platform_win::common::system_status::request_input_profile(
            profile_id,
            Duration::from_secs(5),
        ) {
            Ok(_) => trace_action("status:input-profile-observed"),
            Err(error) => report_error("status:input-profile", error),
        }
        if let Some(start) = *start_window.borrow() {
            let _ = start.update(app, |_, window, cx| {
                window.activate_window();
                cx.notify();
            });
            trace_action("start:ime-focus-restored");
        }
        return;
    }
    let volume = matches!(action, SystemStatusAction::SetVolume(_));
    match commands.submit(system_status_command(action)) {
        Ok(()) if volume => trace_action("status:volume-coalesced"),
        Ok(()) => {}
        Err(error) => report_error("status:command-queue", error),
    }
}

fn run_status_command(
    command: SystemStatusCommand,
    client: &mut SystemStatusClient,
    reconciler: &mut StatusReconciler,
) {
    if reconciler.snapshot().is_none()
        && let Ok(snapshot) = client.request(&SystemStatusHostRequest::Snapshot, Duration::from_millis(500))
    {
        reconciler.apply(snapshot);
    }
    let execution = execute_system_status_command(
        command,
        Duration::from_millis(1_000),
        reconciler,
        |request, timeout| client.request(request, timeout),
        unix_time_ms,
    );
    match execution {
        Ok(execution) => {
            if let SystemStatusHostResponse::Terminal(terminal) = &execution.response
                && !matches!(
                    terminal.terminal,
                    SystemStatusTerminalKind::Observed | SystemStatusTerminalKind::Accepted
                )
            {
                report_error(
                    "status:command",
                    format!("{:?}: {}", terminal.terminal, terminal.message),
                );
            }
            if execution.recovered_stale_generation {
                trace_action("status:command-generation-recovered");
            }
            trace_action("status:command-terminal");
        }
        Err(SystemStatusCommandFailure::ProviderUnavailable) => {
            trace_action("status:command-provider-unavailable");
        }
        Err(failure) => {
            report_error("status:command", failure.message());
            if failure.provider_failed() {
                reconciler.provider_unavailable();
                trace_action("status:command-provider-failed");
            } else {
                trace_action("status:command-rejected");
            }
        }
    }
}

fn fixed_label() -> String {
    live_desktop_catalog().t("desktop-superexplorer")
}

fn system_flyout_presentation(
    catalog: Catalog,
    appearance: gpui::WindowAppearance,
) -> SystemFlyoutPresentation {
    use platform_win::common::appearance::DesktopAppearance;
    let theme = match taskbar_ui::desktop_appearance(appearance) {
        DesktopAppearance::Dark => SystemFlyoutTheme::Dark,
        DesktopAppearance::HighContrast => SystemFlyoutTheme::HighContrast,
        DesktopAppearance::Light => SystemFlyoutTheme::Light,
    };
    SystemFlyoutPresentation::new(theme, catalog)
}

fn fixed_node(monitor: &str, icon: Option<IconData>) -> AccessibleNode {
    let selected = std::env::var_os("SUPERDESKTOP_VERIFICATION_DESKTOP_SELECTED").is_some();
    let mut node = AccessibleNode::fixed_superexplorer(monitor, selected, selected);
    node.name = fixed_label();
    node.icon = icon;
    node
}

fn superexplorer_executable() -> Option<PathBuf> {
    let resolved = resolve_superexplorer().ok()?;
    trace_action(&format!("superexplorer:source:{:?}", resolved.candidate));
    Some(resolved.path)
}

pub fn run(mode: TaskbarSessionMode, duration: Option<Duration>) -> Result<(), &'static str> {
    enable_per_monitor_v2()?;
    // Both replacement modes own the physical taskbar edge and its shortcuts.
    // Only the full Shell also owns the desktop and minimized windows.
    let shell = mode != TaskbarSessionMode::Preview;
    let owns_session = mode == TaskbarSessionMode::Shell;
    let beside_explorer = mode == TaskbarSessionMode::Taskbar;
    let (taskbar_wake, taskbar_wakes) = async_channel::bounded(1);
    let native_taskbar = if beside_explorer {
        let explorer_wake = taskbar_wake.clone();
        Some(Rc::new(NativeTaskbarLease::acquire(move || {
            let _ = explorer_wake.try_send(());
        })?))
    } else {
        None
    };
    let _downloads_reveal = if owns_session {
        DownloadsRevealSupervisor::start()
    } else {
        None
    };
    let shell_hotkeys = Rc::new(if shell {
        let shell_wake = taskbar_wake.clone();
        let wake = move || {
            let _ = shell_wake.try_send(());
        };
        let started = if beside_explorer {
            platform_win::common::shell_hotkey::ShellHotkeys::start_beside_explorer(wake)
        } else {
            platform_win::common::shell_hotkey::ShellHotkeys::start_with_wake(wake)
        };
        match started {
            Ok(hotkey) => {
                trace_action("win-e:hook-active");
                Some(hotkey)
            }
            Err(error) => {
                report_error("win-e:hook", error);
                None
            }
        }
    } else {
        None
    });
    let snapshot = snapshot_real_monitors()?;
    let (mut settings_store, settings_target) =
        platform_win::common::settings_file::production_settings_store()
            .map_err(|_| "settings-store-init")?;
    let mut persisted_settings = settings_store
        .load(&settings_target)
        .map_err(|_| "settings-store-load")?
        .settings;
    if let Some(hotkeys) = shell_hotkeys.as_ref() {
        hotkeys.set_launcher_shortcut_enabled(persisted_settings.taskbar.launcher_shortcut_enabled);
    }
    let active_locale = resolve_desktop_locale(
        std::env::var("SUPERDESKTOP_LOCALE").ok().as_deref(),
        persisted_settings.locale,
        platform_win::common::taskbar_status::user_locale_name().as_deref(),
    );
    let active_catalog = Catalog::new(active_locale);
    let force_reduce_motion = std::env::var("SUPERDESKTOP_REDUCED_MOTION").as_deref() == Ok("1");
    trace_action(&format!("locale:{}", active_locale.bcp47()));
    let verification_surface = std::env::var("SUPERDESKTOP_VERIFICATION_SURFACE")
        .ok()
        .filter(|surface| !surface.is_empty());
    let keep_windows_desktop = beside_explorer
        || (!shell
            && verification_surface.is_none()
            && persisted_settings.taskbar.keep_windows_desktop_in_preview);
    let start_render_probe = match (shell, duration) {
        (false, Some(_)) => match std::env::var("SUPERDESKTOP_VERIFICATION_START_RENDER").as_deref() {
            Ok("without-icons") => StartRenderProbe::WithoutIcons,
            Ok("load-icons-without-painting") => StartRenderProbe::LoadIconsWithoutPainting,
            Ok("background-only") => StartRenderProbe::BackgroundOnly,
            _ => StartRenderProbe::Full,
        },
        _ => StartRenderProbe::Full,
    };
    if start_render_probe != StartRenderProbe::Full {
        trace_action(&format!("start:render-probe:{start_render_probe:?}"));
    }
    if keep_windows_desktop {
        trace_action("desktop:using-windows-desktop-in-preview");
    }
    if verification_surface.is_some()
        && let Ok(rows) = std::env::var("SUPERDESKTOP_VERIFICATION_TASKBAR_ROWS")
        && let Ok(rows) = rows.parse::<u8>()
    {
        persisted_settings.taskbar.rows = rows.clamp(1, 3);
    }
    let state_matrix = std::env::var_os("SUPERDESKTOP_VERIFICATION_STATE_MATRIX").is_some();
    let task_icon_edge = Rc::new(Cell::new(task_icon_source_edge(&snapshot.monitors)));
    trace_action(&format!(
        "taskbar:icon-source-edge:{}",
        task_icon_edge.get()
    ));
    let task_icon_cache = Rc::new(RefCell::new(TaskIconCache::default()));
    let minimized_window_shelf = Rc::new(RefCell::new(MinimizedWindowShelf::default()));
    let initial_tasks = if state_matrix {
        TaskbarTasks { shared: verification_state_tasks(), by_monitor: None }
    } else {
        let routing = TaskbarWindowRouting::new(
            &snapshot.monitors,
            persisted_settings.taskbar.all_monitors && persisted_settings.taskbar.windows_on_current_monitor,
        );
        visible_tasks(
            snapshot_task_windows().map_err(|error| {
                report_error("taskbar:initial-window-snapshot", error);
                "task-window-snapshot"
            })?,
            &persisted_settings.taskbar.pins,
            persisted_settings.taskbar.combine_groups,
            task_icon_edge.get(),
            &mut task_icon_cache.borrow_mut(),
            &BTreeSet::new(),
            owns_session.then_some(&minimized_window_shelf),
            routing.as_ref(),
            task_window_monitor_name,
        )
    };
    let wallpaper = if keep_windows_desktop {
        None
    } else {
        std::env::var_os("SUPERDESKTOP_WALLPAPER_PATH")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| current_wallpaper_path().ok())
    };
    let auto_hide_verification = verification_surface.as_deref() == Some("taskbar-auto-hide");
    let idle_desktop_verification = verification_surface.as_deref() == Some("desktop-idle");
    let idle_taskbar_verification = verification_surface.as_deref() == Some("taskbar-idle");
    let start_placement_verification =
        verification_surface.as_deref() == Some("start-placement");
    let start_latency_verification = start_placement_verification
        || verification_surface.as_deref() == Some("start-latency");
    let indexed_search_verification =
        verification_surface.as_deref() == Some("start-indexed-search");
    let known_folder_verification =
        verification_surface.as_deref() == Some("start-known-folder");
    let packaged_app_verification =
        verification_surface.as_deref() == Some("start-packaged-application");
    let monitor_discovery_verification = verification_surface.as_deref() == Some("taskbar-hotplug");
    let performance_verification = verification_surface.as_deref() == Some("system-performance");
    let hidden_start_verification = start_latency_verification
        || indexed_search_verification
        || known_folder_verification
        || packaged_app_verification
        || monitor_discovery_verification
        || performance_verification;
    let interactive = verification_surface.is_some()
        && !auto_hide_verification
        && !idle_desktop_verification
        && !idle_taskbar_verification
        && !hidden_start_verification;
    let desktop_namespace = Rc::new(RefCell::new(DesktopNamespaceRuntime::default()));
    let desktop_operations = Rc::new(RefCell::new(DesktopOperationController::default()));
    let (desktop_transfers, transfer_changes) = ProductionTransferRuntime::channel();
    let provider_client = Rc::new(RefCell::new(ProviderClient::adjacent()?));
    let start_search = taskbar_ui::StartSearch::with_indexed_paths(move |query, deadline, cancelled| {
        let started = Instant::now();
        let explorer = resolve_superexplorer().ok();
        let paths = explorer_bridge::query_launcher_indexed_paths(explorer.as_ref(), query, deadline, cancelled);
        if indexed_search_verification {
            trace_action(&format!(
                "start:index-helper:resolved-{}:paths-{}:ms-{}",
                explorer.is_some(),
                paths.len(),
                started.elapsed().as_millis()
            ));
        }
        paths
    }).with_settings_locale(active_catalog).with_live_settings_locale();
    let verification_notifyicon_compatibility = verification_surface.as_deref() == Some("taskbar")
        && std::env::var("SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT")
            .is_ok_and(|value| value == "1");
    // The first request also reads the existing Windows notifications. A timeout
    // here would end the tray host that applications just registered with.
    let notification_start_limit = if shell {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(750)
    };
    let mut initial_notification_client =
        NotificationClient::adjacent(shell || verification_notifyicon_compatibility)?
            .beside_explorer(beside_explorer)
            .with_wake(taskbar_wake.clone());
    if shell
        && !matches!(
            initial_notification_client.request(
                &NotificationMutation::Health,
                notification_start_limit,
            ),
            Ok(NotificationHostResponse::Health(health)) if health.healthy
        )
    {
        return Err("notification-compatibility-handshake");
    }
    let initial_notification_snapshot = match initial_notification_client
        .request(&NotificationMutation::Snapshot, notification_start_limit)
    {
        Ok(NotificationHostResponse::Snapshot(snapshot)) => Some(snapshot),
        _ => None,
    };
    let notification_client = Rc::new(RefCell::new(initial_notification_client));
    let notification_snapshot = Rc::new(RefCell::new(initial_notification_snapshot));
    let (status_commands, status_wake) = SystemStatusCommands::channel();
    let mut status_client = SystemStatusClient::adjacent()?
        .with_disconnect_wake(status_commands.wake.clone());
    let taskbar_state_reconciler = Rc::new(RefCell::new(TaskbarStateReconciler::default()));
    let status_reconciler = Rc::new(RefCell::new(StatusReconciler::default()));
    if let Ok(response) = status_client.request(
        &SystemStatusHostRequest::Snapshot,
        Duration::from_millis(750),
    ) && status_reconciler.borrow_mut().apply(response) {
        trace_action("status:provider-snapshot-ready");
    }
    let mut worker_status = status_reconciler.borrow().clone();
    let settings_store = Rc::new(RefCell::new(settings_store));
    let settings_target = Rc::new(settings_target);
    let persisted_settings = Rc::new(RefCell::new(persisted_settings));
    let terminal = Rc::new(RefCell::new(None::<Result<(), &'static str>>));
    let terminal_for_app = Rc::clone(&terminal);
    let native_taskbar_for_app = native_taskbar.clone();
    let notification_client_at_exit = Rc::clone(&notification_client);
    gpui::Application::with_platform(gpui_platform()?)
        .with_assets(taskbar_ui::TaskbarAssets)
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            {
                let settings = persisted_settings.borrow();
                platform_win::common::appearance::set_desktop_appearance_preferences(
                    settings.theme,
                    settings.accessibility.high_contrast,
                );
            }
            let alt_tab_window = Rc::new(RefCell::new(None::<gpui::WindowHandle<AltTabView>>));
            let provider_refresh_batch = Arc::new(Mutex::new(ProviderRefreshBatch::default()));
            let provider_taskbar_wake = taskbar_wake.clone();
            let provider_batch_for_worker = Arc::clone(&provider_refresh_batch);
            let provider_stop_for_worker = Arc::clone(&status_commands.stopped);
            let status_refresh_requested = Arc::clone(&status_commands.refresh_requested);
            let commands_for_worker = Arc::clone(&status_commands.pending);
            let provider_refresh_worker = Rc::new(RefCell::new(
                std::thread::Builder::new()
                    .name("superdesktop-provider-refresh".into())
                    .spawn(move || {
                        // Taskbar updates must remain available while a status command waits
                        // for Windows to apply a network or audio operation.
                        let taskbar_worker = if shell {
                            let batch = Arc::clone(&provider_batch_for_worker);
                            let stop = Arc::clone(&provider_stop_for_worker);
                            let taskbar_wake = provider_taskbar_wake.clone();
                            TaskbarStateClient::adjacent().ok().and_then(|mut client| {
                                let wake = client.wake_handle();
                                std::thread::Builder::new()
                                    .name("superdesktop-taskbar-provider".into())
                                    .spawn(move || {
                                        while !stop.load(Ordering::Acquire) {
                                            if let Some(result) = client.take_update() {
                                                if let Ok(mut batch) = batch.lock() {
                                                    batch.taskbar = Some(result.map_err(ToOwned::to_owned));
                                                    drop(batch);
                                                    let _ = taskbar_wake.try_send(());
                                                }
                                            } else {
                                                client.wait_for_activity();
                                            }
                                        }
                                    })
                                    .ok()
                                    .map(|worker| (worker, wake))
                            })
                        } else {
                            None
                        };
                        let interval = Duration::from_millis(500);
                        let mut next_status = Instant::now() + interval;
                        while !provider_stop_for_worker.load(Ordering::Acquire) {
                            let disconnected = status_client.retire_disconnected();
                            let command = if disconnected {
                                None
                            } else {
                                commands_for_worker
                                    .lock()
                                    .ok()
                                    .and_then(|mut queue| queue.pop_front())
                            };
                            let continue_immediately = disconnected || command.is_some();
                            let refresh_requested = !continue_immediately
                                && status_refresh_requested.swap(false, Ordering::AcqRel);
                            let status_result = if disconnected {
                                worker_status.provider_unavailable();
                                next_status = Instant::now() + interval;
                                Some(Err("status-response-unavailable".into()))
                            } else if let Some(command) = command {
                                run_status_command(command, &mut status_client, &mut worker_status);
                                next_status = Instant::now() + interval;
                                Some(
                                    worker_status.snapshot().cloned()
                                        .map(SystemStatusHostResponse::Snapshot)
                                        .ok_or_else(|| "status-command-provider-unavailable".into()),
                                )
                            } else if refresh_requested || Instant::now() >= next_status {
                                let result = status_client.request(
                                    &SystemStatusHostRequest::Snapshot,
                                    Duration::from_millis(250),
                                );
                                next_status = Instant::now() + interval;
                                match &result {
                                    Ok(response) => {
                                        if refresh_requested {
                                            trace_action("status:resume-snapshot-received");
                                        }
                                        worker_status.apply(response.clone());
                                    }
                                    Err(_) => {
                                        worker_status.provider_unavailable();
                                    }
                                }
                                Some(result.map_err(ToOwned::to_owned))
                            } else {
                                None
                            };
                            if let Some(result) = status_result
                                && let Ok(mut batch) = provider_batch_for_worker.lock()
                            {
                                batch.status = Some(result);
                                drop(batch);
                                let _ = provider_taskbar_wake.try_send(());
                            }
                            if !continue_immediately {
                                let until_snapshot =
                                    next_status.saturating_duration_since(Instant::now());
                                if matches!(
                                    status_wake.recv_timeout(until_snapshot),
                                    Err(mpsc::RecvTimeoutError::Disconnected)
                                ) {
                                    break;
                                }
                            }
                        }
                        provider_stop_for_worker.store(true, Ordering::Release);
                        if let Some((worker, wake)) = taskbar_worker {
                            let _ = wake.try_send(());
                            let _ = worker.join();
                        }
                    })
                    .ok(),
            ));
            let mut desktop_handles = Vec::new();
            let leases = Rc::new(RefCell::new(Vec::<ControlledShellCapability>::new()));
            let attention_runtime = Rc::new(RefCell::new(AttentionRuntime::default()));
            let taskbar_context_window =
                Rc::new(RefCell::new(None::<gpui::WindowHandle<TaskbarContextView>>));
            let taskbar_settings_window =
                Rc::new(RefCell::new(None::<gpui::WindowHandle<TaskbarSettingsView>>));
            let init_error = Rc::new(RefCell::new(None::<&'static str>));
            for monitor in snapshot.monitors.clone() {
                if !keep_windows_desktop && !matches!(
                    verification_surface.as_deref(),
                    Some("taskbar" | "taskbar-auto-hide" | "taskbar-idle")
                ) && !hidden_start_verification {
                    let desktop_monitor = monitor.clone();
                    let desktop_error = Rc::clone(&init_error);
                    let desktop_namespace_for_view = Rc::clone(&desktop_namespace);
                    let desktop_operations_for_view = Rc::clone(&desktop_operations);
                    let desktop_transfers_for_view = desktop_transfers.clone();
                    let provider_client_for_view = Rc::clone(&provider_client);
                    let desktop_settings_for_view = Rc::clone(&persisted_settings);
                    let desktop_store_for_view = Rc::clone(&settings_store);
                    let desktop_target_for_view = Rc::clone(&settings_target);
                    let desktop = cx.open_window(options(&monitor, false, interactive, shell, 2), move |window, cx| {
                        if interactive {
                            window.activate_window();
                        }
                        let width = desktop_monitor.bounds.right - desktop_monitor.bounds.left;
                        let height = desktop_monitor.bounds.bottom - desktop_monitor.bounds.top;
                        if !interactive
                            && let Err(error) = hwnd(window).and_then(|value| {
                                configure_and_show_desktop_window(
                                    value,
                                    desktop_monitor.bounds.left,
                                    desktop_monitor.bounds.top,
                                    width,
                                    height,
                                )
                                .map_err(|_| "desktop-window-configure")
                            })
                        {
                            *desktop_error.borrow_mut() = Some(error);
                        }
                        cx.new(move |cx| {
                            let monitor_key = desktop_monitor.device_name.clone();
                            let desktop_settings = desktop_settings_for_view.borrow().desktop.clone();
                            let nodes = refresh_desktop_namespace(
                                &desktop_namespace_for_view,
                                &monitor_key,
                                desktop_settings.sort_key,
                                desktop_settings.sort_direction,
                            );
                            let persisted_item_positions = desktop_settings_for_view
                                .borrow()
                                .desktop_positions
                                .iter()
                                .filter(|position| position.monitor_id == monitor_key)
                                .map(|position| {
                                    (
                                        position.item_id.clone(),
                                        (position.logical_x as f32, position.logical_y as f32),
                                    )
                                })
                                .collect::<BTreeMap<_, _>>();
                            let item_positions = reconcile_desktop_item_positions(
                                &nodes,
                                &persisted_item_positions,
                            );
                            let activation_namespace = Rc::clone(&desktop_namespace_for_view);
                            let recycle_namespace = Rc::clone(&desktop_namespace_for_view);
                            let recycle_operations = Rc::clone(&desktop_operations_for_view);
                            let permanent_delete_namespace =
                                Rc::clone(&desktop_namespace_for_view);
                            let permanent_delete_operations =
                                Rc::clone(&desktop_operations_for_view);
                            let rename_namespace = Rc::clone(&desktop_namespace_for_view);
                            let rename_operations = Rc::clone(&desktop_operations_for_view);
                            let transfer_namespace = Rc::clone(&desktop_namespace_for_view);
                            let transfer_operations = Rc::clone(&desktop_operations_for_view);
                            let transfer_runtime = desktop_transfers_for_view.clone();
                            let external_drop_namespace = Rc::clone(&desktop_namespace_for_view);
                            let external_drop_operations = Rc::clone(&desktop_operations_for_view);
                            let external_drop_runtime = desktop_transfers_for_view.clone();
                            let context_namespace = Rc::clone(&desktop_namespace_for_view);
                            let context_provider = Rc::clone(&provider_client_for_view);
                            let invocation_provider = Rc::clone(&provider_client_for_view);
                            let properties_namespace = Rc::clone(&desktop_namespace_for_view);
                            let new_folder_namespace = Rc::clone(&desktop_namespace_for_view);
                            let refresh_namespace = Rc::clone(&desktop_namespace_for_view);
                            let refresh_monitor = monitor_key.clone();
                            let refresh_settings = Rc::clone(&desktop_settings_for_view);
                            let sort_namespace = Rc::clone(&desktop_namespace_for_view);
                            let sort_monitor = monitor_key.clone();
                            let sort_settings = Rc::clone(&desktop_settings_for_view);
                            let sort_store = Rc::clone(&desktop_store_for_view);
                            let sort_target = Rc::clone(&desktop_target_for_view);
                            let position_settings = Rc::clone(&desktop_settings_for_view);
                            let position_store = Rc::clone(&desktop_store_for_view);
                            let position_target = Rc::clone(&desktop_target_for_view);
                            let position_monitor = monitor_key.clone();
                            let cancel_transfer_runtime = desktop_transfers_for_view.clone();
                            let cancel_transfer_operations =
                                Rc::clone(&desktop_operations_for_view);
                            let view = DesktopView::new(
                                nodes,
                                false,
                            )
                            .with_item_positions(item_positions)
                            .with_fixed_action(Rc::new(launch_superexplorer))
                            .with_item_action(Rc::new(move |stable_id| {
                                activate_desktop_item(&activation_namespace, stable_id)
                            }))
                            .with_item_recycle_action(Rc::new(move |stable_id| {
                                recycle_desktop_item(
                                    &recycle_namespace,
                                    &recycle_operations,
                                    stable_id,
                                )
                            }))
                            .with_item_permanent_delete_action(Rc::new(move |stable_id| {
                                permanently_delete_desktop_item(
                                    &permanent_delete_namespace,
                                    &permanent_delete_operations,
                                    stable_id,
                                )
                            }))
                            .with_item_rename_action(Rc::new(move |stable_id, new_name| {
                                rename_desktop_item(
                                    &rename_namespace,
                                    &rename_operations,
                                    stable_id,
                                    new_name,
                                )
                            }))
                            .with_item_transfer_action(Rc::new(move |source, destination| {
                                transfer_desktop_item(
                                    &transfer_namespace,
                                    &transfer_operations,
                                    &transfer_runtime,
                                    source,
                                    destination,
                                )
                            }))
                            .with_item_reposition_action(Rc::new(move |stable_id, x, y| {
                                let mut settings = position_settings.borrow().clone();
                                let next_revision = settings
                                    .desktop_positions
                                    .iter()
                                    .map(|position| position.layout_revision)
                                    .max()
                                    .unwrap_or_default()
                                    .saturating_add(1);
                                settings.desktop_positions.retain(|position| {
                                    position.monitor_id != position_monitor
                                        || position.item_id != stable_id
                                });
                                settings.desktop_positions.push(settings_store::DesktopPosition {
                                    monitor_id: position_monitor.clone(),
                                    item_id: stable_id.to_owned(),
                                    logical_x: x.round() as i32,
                                    logical_y: y.round() as i32,
                                    layout_revision: next_revision,
                                });
                                match position_store.borrow_mut().save(&position_target, &settings) {
                                    Ok(saved) => {
                                        *position_settings.borrow_mut() = saved;
                                        trace_action("desktop:position-persisted");
                                    }
                                    Err(_) => trace_action("desktop:position-persist-failed"),
                                }
                            }))
                            .with_external_drop_action(Rc::new(move |paths| {
                                import_external_desktop_items(
                                    &external_drop_namespace,
                                    &external_drop_operations,
                                    &external_drop_runtime,
                                    paths,
                                )
                            }))
                            .with_cancel_transfer_action(Rc::new(move || {
                                for correlation_id in cancel_transfer_runtime.cancel() {
                                    let _ = cancel_transfer_operations
                                        .borrow_mut()
                                        .cancel(correlation_id);
                                }
                                trace_action("desktop:transfer-cancel-requested");
                            }))
                            .with_context_menu_action(Rc::new(move |stable_id| {
                                enumerate_desktop_context_menu(
                                    &context_namespace,
                                    &context_provider,
                                    stable_id,
                                )
                            }))
                            .with_context_invoke_action(Rc::new(move |invocation| {
                                invoke_desktop_context_menu(&invocation_provider, invocation)
                            }))
                            .with_item_properties_action(Rc::new(move |stable_id| {
                                show_desktop_item_properties(&properties_namespace, stable_id)
                            }))
                            .with_background_new_action(Rc::new(move || {
                                create_desktop_folder(&new_folder_namespace)
                            }))
                            .with_refresh_action(Rc::new(move || {
                                let desktop = refresh_settings.borrow().desktop.clone();
                                refresh_desktop_namespace(
                                    &refresh_namespace,
                                    &refresh_monitor,
                                    desktop.sort_key,
                                    desktop.sort_direction,
                                )
                            }))
                            .with_sort_action(Rc::new(move |command| {
                                let mut settings = sort_settings.borrow().clone();
                                match command {
                                    "sort-name" => settings.desktop.sort_key = DesktopSortKey::Name,
                                    "sort-kind" => settings.desktop.sort_key = DesktopSortKey::Kind,
                                    "sort-size" => settings.desktop.sort_key = DesktopSortKey::Size,
                                    "sort-modified" => settings.desktop.sort_key = DesktopSortKey::Modified,
                                    "sort-ascending" => settings.desktop.sort_direction = DesktopSortDirection::Ascending,
                                    "sort-descending" => settings.desktop.sort_direction = DesktopSortDirection::Descending,
                                    _ => {}
                                }
                                if let Ok(saved) = sort_store.borrow_mut().save(&sort_target, &settings) {
                                    *sort_settings.borrow_mut() = saved;
                                }
                                let desktop = sort_settings.borrow().desktop.clone();
                                refresh_desktop_namespace(
                                    &sort_namespace,
                                    &sort_monitor,
                                    desktop.sort_key,
                                    desktop.sort_direction,
                                )
                            }))
                            .with_rendered_action(Rc::new(trace_rendered_frame));
                            if interactive {
                                view.enable_keyboard_focus(window, cx)
                            } else {
                                view
                            }
                        })
                    });
                    let Ok(desktop) = desktop else {
                        *terminal_for_app.borrow_mut() = Some(Err("desktop-window-open"));
                        cx.quit();
                        return;
                    };
                    desktop_handles.push(desktop);
                }

            }

            if let Some(path) = wallpaper.clone().filter(|_| !desktop_handles.is_empty()) {
                let viewport = snapshot.monitors.iter().fold(
                    ImageSize { width: 0, height: 0 },
                    |size, monitor| ImageSize {
                        width: size.width.max(
                            monitor.bounds.right.saturating_sub(monitor.bounds.left).max(0) as u32,
                        ),
                        height: size.height.max(
                            monitor.bounds.bottom.saturating_sub(monitor.bounds.top).max(0) as u32,
                        ),
                    },
                );
                let handles = desktop_handles.clone();
                let app = cx.to_async();
                let background = cx.background_executor().clone();
                cx.foreground_executor().spawn(async move {
                    let prepared = background.spawn(async move {
                        let prepared = load_wallpaper_for_viewport(&path, viewport);
                        (path, prepared)
                    }).await;
                    let (source, raster) = match prepared {
                        (_, Ok(Some(wallpaper))) => (
                            gpui::ImageSource::from(wallpaper.image),
                            Some((wallpaper.original_size, wallpaper.render_size)),
                        ),
                        (path, _) => (gpui::ImageSource::from(path), None),
                    };
                    let _ = app.try_update(|app| {
                        let mut updated = false;
                        for handle in handles {
                            updated |= handle.update(app, |view, _, cx| {
                                view.set_wallpaper_source(source.clone());
                                cx.notify();
                            }).is_ok();
                        }
                        if updated {
                            trace_action("wallpaper:loaded");
                            if let Some((original, render)) = raster {
                                trace_action(&format!(
                                    "wallpaper:raster:{}x{}:{}x{}",
                                    original.width, original.height, render.width, render.height,
                                ));
                            }
                        }
                    });
                }).detach();
            }

            trace_action(&format!("desktop:owned-surfaces:{}", desktop_handles.len()));
            let live_taskbars = Rc::new(RefCell::new(Vec::<LiveTaskbar>::new()));
            let show_desktop_session = Rc::new(RefCell::new(ShowDesktopSession::default()));
            let factory_leases = Rc::clone(&leases);
            let factory_settings_store = Rc::clone(&settings_store);
            let factory_settings_target = Rc::clone(&settings_target);
            let factory_persisted_settings = Rc::clone(&persisted_settings);
            let factory_minimized_window_shelf = Rc::clone(&minimized_window_shelf);
            let factory_provider_client = Rc::clone(&provider_client);
            let factory_notification_client = Rc::clone(&notification_client);
            let factory_notification_snapshot = Rc::clone(&notification_snapshot);
            let factory_status_reconciler = Rc::clone(&status_reconciler);
            let factory_taskbar_context_window = Rc::clone(&taskbar_context_window);
            let factory_taskbar_settings_window = Rc::clone(&taskbar_settings_window);
            let system_performance_window = Rc::new(RefCell::new(None));
            let performance_window_for_factory = Rc::clone(&system_performance_window);
            let factory_provider_refresh_worker = Rc::clone(&provider_refresh_worker);
            let factory_start_search = start_search.clone();
            let factory_status_commands = status_commands.clone();
            let open_taskbar = move |cx: &mut App, monitor: MonitorRecord, taskbar_tasks: Vec<AccessibleTask>, initial: bool|
                -> Result<LiveTaskbar, &'static str> {
                let interactive = interactive && initial;
                let leases = &factory_leases;
                let settings_store = &factory_settings_store;
                let settings_target = &factory_settings_target;
                let persisted_settings = &factory_persisted_settings;
                let minimized_window_shelf = &factory_minimized_window_shelf;
                let provider_client = &factory_provider_client;
                let notification_client = &factory_notification_client;
                let notification_snapshot = &factory_notification_snapshot;
                let status_reconciler = &factory_status_reconciler;
                let taskbar_context_window = &factory_taskbar_context_window;
                let taskbar_settings_window = &factory_taskbar_settings_window;
                let provider_refresh_worker = &factory_provider_refresh_worker;
                let start_search = &factory_start_search;
                let status_commands = &factory_status_commands;
                let taskbar_monitor = monitor.clone();
                let auto_hide_monitor = Arc::new(Mutex::new(Some(taskbar_monitor.clone())));
                let notification_overflow_settings = Rc::clone(&persisted_settings);
                let taskbar_error = Rc::new(RefCell::new(None));
                let factory_error = Rc::clone(&taskbar_error);
                let taskbar_leases = Rc::clone(&leases);
                let taskbar_resize_leases = Rc::clone(&leases);
                let taskbar_resize_store = Rc::clone(&settings_store);
                let taskbar_resize_target = Rc::clone(&settings_target);
                let taskbar_resize_settings = Rc::clone(&persisted_settings);
                let taskbar_resize_monitor = Arc::clone(&auto_hide_monitor);
                let taskbar_resize_settle = Rc::new(RefCell::new(None::<Instant>));
                let auto_hide_resize_settle = Rc::clone(&taskbar_resize_settle);
                let auto_hide_state = Rc::new(RefCell::new(AutoHideState::Visible));
                let auto_hide_enabled =
                    Rc::new(RefCell::new(persisted_settings.borrow().taskbar.auto_hide));
                let auto_hide_fast_hidden = Arc::new(AtomicBool::new(false));
                let auto_hide_fast_enabled = Arc::new(AtomicBool::new(
                    persisted_settings.borrow().taskbar.auto_hide,
                ));
                let auto_hide_fast_rows = Arc::new(AtomicU64::new(u64::from(
                    persisted_settings.borrow().taskbar.rows,
                )));
                let auto_hide_top_edge = Arc::new(AtomicBool::new(
                    persisted_settings.borrow().taskbar.edge == TaskbarEdge::Top,
                ));
                let auto_hide_worker_stop = Arc::new(AtomicBool::new(false));
                let auto_hide_worker_handle =
                    Rc::new(RefCell::new(None::<std::thread::JoinHandle<()>>));
                let start_window = Rc::new(RefCell::new(None::<gpui::WindowHandle<StartView>>));
                let start_window_for_taskbar = Rc::clone(&start_window);
                let start_window_for_status = Rc::clone(&start_window);
                let show_desktop_session_for_taskbar = Rc::clone(&show_desktop_session);
                let show_desktop_session_for_context = Rc::clone(&show_desktop_session);
                let minimized_shelf_for_taskbar = Rc::clone(&minimized_window_shelf);
                let minimized_shelf_for_task = Rc::clone(&minimized_window_shelf);
                let task_pins = Rc::clone(&persisted_settings);
                let minimized_shelf_for_gesture = Rc::clone(&minimized_window_shelf);
                let area_settings = Rc::clone(&persisted_settings);
                let area_store = Rc::clone(&settings_store);
                let area_target = Rc::clone(&settings_target);
                let minimized_shelf_for_context = Rc::clone(&minimized_window_shelf);
                let minimized_shelf_for_jump_list = Rc::clone(&minimized_window_shelf);
                let start_search_for_taskbar = start_search.clone();
                let start_settings_store = Rc::clone(&settings_store);
                let start_settings_target = Rc::clone(&settings_target);
                let start_persisted_settings = Rc::clone(&persisted_settings);
                let start_monitor = Arc::clone(&auto_hide_monitor);
                let flyout_window = TaskFlyoutSlot::default();
                let flyout_window_for_taskbar = Rc::clone(&flyout_window);
                let flyout_window_for_hover = Rc::clone(&flyout_window);
                let flyout_monitor = Arc::clone(&auto_hide_monitor);
                let flyout_hover_monitor = Arc::clone(&auto_hide_monitor);
                let hover_preview_controller =
                    Rc::new(RefCell::new(HoverPreviewController::default()));
                let hover_preview_for_click = Rc::clone(&hover_preview_controller);
                let hover_preview_for_task = Rc::clone(&hover_preview_controller);
                let detached_hover_preview = Rc::clone(&hover_preview_controller);
                let live_hover_preview = Rc::clone(&hover_preview_controller);
                let taskbar_hwnd_identity = Rc::new(Cell::new(0_isize));
                let active_preview_hwnd = Rc::new(Cell::new(0_isize));
                let detached_preview_hwnd = Rc::clone(&active_preview_hwnd);
                let live_preview_hwnd = Rc::clone(&active_preview_hwnd);
                let jump_list_window =
                    Rc::new(RefCell::new(None::<gpui::WindowHandle<JumpListView>>));
                let jump_list_window_for_taskbar = Rc::clone(&jump_list_window);
                let jump_list_monitor = Arc::clone(&auto_hide_monitor);
                let jump_list_provider = Rc::clone(&provider_client);
                let jump_settings_store = Rc::clone(&settings_store);
                let jump_settings_target = Rc::clone(&settings_target);
                let jump_persisted_settings = Rc::clone(&persisted_settings);
                let task_view_window =
                    Rc::new(RefCell::new(None::<gpui::WindowHandle<TaskViewSurface>>));
                let task_view_window_for_taskbar = Rc::clone(&task_view_window);
                let task_view_monitor = Arc::clone(&auto_hide_monitor);
                let notification_client_for_taskbar = Rc::clone(&notification_client);
                let notification_client_for_overflow = Rc::clone(&notification_client);
                let notification_client_for_center = Rc::clone(&notification_client);
                let notification_snapshot_for_center = Rc::clone(&notification_snapshot);
                let notification_overflow_window = Rc::new(RefCell::new(None::<
                    gpui::WindowHandle<NotificationOverflowView>,
                >));
                let notification_overflow_window_for_taskbar =
                    Rc::clone(&notification_overflow_window);
                let notification_overflow_monitor = Arc::clone(&auto_hide_monitor);
                let status_for_taskbar = Rc::clone(&status_reconciler);
                let status_commands_for_taskbar = status_commands.clone();
                let system_flyout_window = Rc::new(RefCell::new(None::<(
                    SystemFlyoutKind,
                    gpui::WindowHandle<SystemFlyoutView>,
                )>));
                let system_flyout_window_for_taskbar = Rc::clone(&system_flyout_window);
                let system_flyout_window_for_context = Rc::clone(&system_flyout_window);
                let system_flyout_monitor = Arc::clone(&auto_hide_monitor);
                let system_flyout_settings = Rc::clone(&persisted_settings);
                let system_flyout_status = Rc::clone(&status_reconciler);
                let system_flyout_commands = status_commands.clone();
                let system_flyout_start = Rc::clone(&start_window);
                let system_context_window = Rc::new(RefCell::new(None::<(
                    SystemControlContextKind,
                    u64,
                    gpui::WindowHandle<SystemControlContextView>,
                )>));
                let system_context_generation = Rc::new(Cell::new(0_u64));
                let system_context_window_for_taskbar = Rc::clone(&system_context_window);
                let system_context_window_for_flyout = Rc::clone(&system_context_window);
                let system_context_generation_for_taskbar = Rc::clone(&system_context_generation);
                let system_context_monitor = Arc::clone(&auto_hide_monitor);
                let system_context_settings = Rc::clone(&persisted_settings);
                let system_context_commands = status_commands.clone();
                let system_context_start = Rc::clone(&start_window);
                let context_window_for_taskbar = Rc::clone(&taskbar_context_window);
                let settings_window_for_context = Rc::clone(&taskbar_settings_window);
                let performance_window_for_context = Rc::clone(&performance_window_for_factory);
                let context_monitor = Arc::clone(&auto_hide_monitor);
                let context_settings_store = Rc::clone(&settings_store);
                let context_settings_target = Rc::clone(&settings_target);
                let context_persisted_settings = Rc::clone(&persisted_settings);
                let context_leases = Rc::clone(&leases);
                let pin_order_store = Rc::clone(&settings_store);
                let task_drag_hover = Rc::new(RefCell::new((String::new(), 0u64)));
                let pin_order_target = Rc::clone(&settings_target);
                let pin_order_settings = Rc::clone(&persisted_settings);
                let (production_taskbar_settings, reduce_motion) = {
                    let settings = persisted_settings.borrow();
                    (settings.taskbar.clone(), settings.accessibility.reduce_motion || force_reduce_motion)
                };
                let close_monitor = Arc::clone(&auto_hide_monitor);
                let close_settings = Rc::clone(&persisted_settings);
                let close_worker_stop = Arc::clone(&auto_hide_worker_stop);
                let close_worker_handle = Rc::clone(&auto_hide_worker_handle);
                let close_status_commands = status_commands.clone();
                let close_provider_worker = Rc::clone(&provider_refresh_worker);
                let close_shared_provider = initial && monitor.primary;
                let worker_monitor = Arc::clone(&auto_hide_monitor);
                let worker_hidden = Arc::clone(&auto_hide_fast_hidden);
                let worker_enabled = Arc::clone(&auto_hide_fast_enabled);
                let worker_rows = Arc::clone(&auto_hide_fast_rows);
                let worker_top_edge = Arc::clone(&auto_hide_top_edge);
                let preview_top_edge_for_click = Arc::clone(&auto_hide_top_edge);
                let preview_top_edge_for_hover = Arc::clone(&auto_hide_top_edge);
                let worker_stop = Arc::clone(&auto_hide_worker_stop);
                let worker_handle_slot = Rc::clone(&auto_hide_worker_handle);
                let flyout_window_for_context_seed = Rc::clone(&flyout_window);
                let taskbar_monitor_name = taskbar_monitor.device_name.clone();
                let taskbar_bounds_mode =
                    taskbar_uses_monitor_bounds(shell, trusted_explorer_shell_present);
                // Once Explorer is absent, every owned surface and worker must use the
                // same physical monitor anchor as the taskbar itself. Mixing the raw
                // preview flag with the effective taskbar mode creates a full native-
                // taskbar-height gap and breaks auto-hide at the physical screen edge.
                let shell = taskbar_bounds_mode;
                let taskbar_for_settings = Rc::new(RefCell::new(None::<gpui::WindowHandle<TaskbarView>>));
                let settings_owner = Rc::clone(&taskbar_for_settings);
                let mut taskbar_options = options_at_taskbar_edge(
                    &monitor,
                    production_taskbar_settings.edge,
                    |monitor| options(
                        monitor, true, interactive, taskbar_bounds_mode,
                        production_taskbar_settings.rows,
                    ),
                );
                if hidden_start_verification {
                    taskbar_options.show = start_placement_verification;
                    taskbar_options.focus = false;
                }
                let taskbar = cx.open_window(
                    taskbar_options,
                    move |window, cx| {
                    if let Ok(raw) = hwnd(window) {
                        taskbar_hwnd_identity.set(raw);
                    }
                    if interactive {
                        window.activate_window();
                    }
                    let geometry = taskbar_physical_geometry_at(
                        &taskbar_monitor,
                        taskbar_bounds_mode,
                        production_taskbar_settings.rows,
                        production_taskbar_settings.edge,
                    );
                    let width = geometry.width;
                    let height = geometry.height;
                    window.on_window_should_close(cx, move |window, _| {
                        stop_taskbar_reveal_worker(&close_worker_stop, &close_worker_handle);
                        if close_shared_provider {
                            close_status_commands.stop();
                            if let Some(worker) = close_provider_worker.borrow_mut().take() {
                                let _ = worker.join();
                            }
                        }
                        if let Ok(raw) = hwnd(window)
                            && let Some(monitor) = close_monitor.lock().ok().and_then(|monitor| monitor.clone())
                        {
                            let settings = close_settings.borrow();
                            let close_geometry = taskbar_physical_geometry_at(
                                &monitor,
                                shell,
                                settings.taskbar.rows,
                                settings.taskbar.edge,
                            );
                            let _ = move_owned_taskbar_client(
                                raw,
                                close_geometry.left,
                                close_geometry.top,
                                close_geometry.width,
                                close_geometry.height,
                            );
                            trace_action("taskbar:auto-hide-close-visible");
                        }
                        true
                    });
                    let configured = hwnd(window).and_then(|value| {
                        if hidden_start_verification {
                            if start_placement_verification {
                                configure_and_show_taskbar_window(
                                    value,
                                    geometry.left,
                                    geometry.top,
                                    geometry.width,
                                    geometry.height,
                                )
                                .map_err(|_| "taskbar-placement-verification")?;
                            }
                            return Ok(());
                        }
                        let mut lease = ControlledShellCapability::attach_controlled_window(value)
                            .map_err(|_| "taskbar-capability-attach")?;
                        let force_appbar_unavailable = force_appbar_unavailable_for_verification();
                        let appbar_available = if force_appbar_unavailable {
                            false
                        } else {
                            !shell
                                || production_taskbar_settings.auto_hide
                                || lease.register_appbar().is_ok()
                        };
                        lease
                            .register_shell_hook()
                            .map_err(|_| "taskbar-hook-register")?;
                        if !appbar_available && (shell || force_appbar_unavailable) {
                            trace_action("taskbar:appbar-unavailable-owned-shell");
                            trace_action("taskbar:appbar-fallback-geometry-active");
                        } else if shell && production_taskbar_settings.auto_hide {
                            trace_action("taskbar:auto-hide-appbar-skipped");
                        } else {
                            trace_action("taskbar:preview-shell-hook-owned");
                        }
                        set_owned_taskbar_dock(
                            value,
                            !production_taskbar_settings.locked,
                            production_taskbar_settings.edge,
                        )
                        .map_err(|_| "taskbar-resize-style-configure")?;
                        configure_and_show_taskbar_window(
                            value,
                            geometry.left,
                            geometry.top,
                            width,
                            height,
                        )
                        .map_err(|_| "taskbar-window-configure")?;
                        let reveal_worker = std::thread::Builder::new()
                            .name("superdesktop-auto-hide-reveal".into())
                            .spawn(move || {
                                while !worker_stop.load(Ordering::Acquire) {
                                    if !worker_hidden.load(Ordering::Acquire) {
                                        std::thread::park();
                                        continue;
                                    }
                                    if worker_enabled.load(Ordering::Acquire)
                                        && let Some(monitor) = worker_monitor.lock().ok().and_then(|monitor| monitor.clone())
                                    {
                                        let edge = TaskbarEdge::from_top(worker_top_edge.load(Ordering::Acquire));
                                        let anchor = taskbar_screen_edge(&monitor, shell, edge);
                                        let rows = worker_rows.load(Ordering::Acquire).clamp(1, 3)
                                            as u8;
                                        let height = taskbar_physical_geometry_at(
                                            &monitor,
                                            shell,
                                            rows,
                                            edge,
                                        )
                                        .height;
                                        if let Some(endpoints) = taskbar_auto_hide_endpoints(&monitor, shell, height, edge)
                                            && let Ok((x, y)) = physical_cursor_position()
                                        {
                                            if y.abs_diff(anchor) <= 4 {
                                                trace_action(&format!(
                                                    "taskbar:auto-hide-fast-cursor:{x}:{y}:{anchor}"
                                                ));
                                            }
                                            if endpoints
                                                .reveal
                                                .contains(taskbar_ui::PhysicalPoint { x, y })
                                            && post_owned_taskbar_reveal(
                                                value,
                                                endpoints.visible.left,
                                                endpoints.visible.top,
                                                endpoints.visible.height(),
                                                edge,
                                            )
                                            .is_ok()
                                            {
                                                worker_hidden.store(false, Ordering::Release);
                                                trace_action("taskbar:auto-hide-fast-shown");
                                            }
                                        }
                                    }
                                    std::thread::park_timeout(Duration::from_millis(50));
                                }
                            })
                            .map_err(|_| "taskbar-auto-hide-worker-spawn")?;
                        *worker_handle_slot.borrow_mut() = Some(reveal_worker);
                        if lease.appbar_registered() && !production_taskbar_settings.auto_hide {
                            lease
                                .reserve_taskbar_edge(
                                    ScreenRect {
                                        left: taskbar_monitor.bounds.left,
                                        top: taskbar_monitor.bounds.top,
                                        right: taskbar_monitor.bounds.right,
                                        bottom: taskbar_monitor.bounds.bottom,
                                    },
                                    height,
                                    production_taskbar_settings.edge,
                                    )
                                .map_err(|_| "taskbar-work-area-reserve")?;
                        }
                        taskbar_leases.borrow_mut().push(lease);
                        if shell {
                            trace_action("taskbar:appbar-owned");
                        }
                        Ok(())
                    });
                    if let Err(error) = configured {
                        *taskbar_error.borrow_mut() = Some(error);
                    }
                    cx.new(move |cx| {
                        let focus_handle = interactive.then(|| cx.focus_handle());
                        if let Some(handle) = &focus_handle {
                            window.focus(handle, cx);
                        }
                        let taskbar_overlays = taskbar_tasks
                            .iter()
                            .filter_map(|task| {
                                let overlay = if state_matrix {
                                    verification_task_overlay(task)
                                } else {
                                    taskbar_ui::TaskOverlay {
                                        attention: task.attention,
                                        ..Default::default()
                                    }
                                };
                                (overlay != taskbar_ui::TaskOverlay::default())
                                    .then(|| (task.stable_id.clone(), overlay))
                            })
                            .collect();
                        let previews_enabled_for_click =
                            production_taskbar_settings.previews_enabled;
                        let previews_enabled_for_hover =
                            production_taskbar_settings.previews_enabled;
                        let preview_owned_shell_for_click = shell;
                        let preview_owned_shell_for_hover = shell;
                        let preview_taskbar_rows_for_click = production_taskbar_settings.rows;
                        let preview_taskbar_rows_for_hover = production_taskbar_settings.rows;
                        let jump_list_taskbar_rows = production_taskbar_settings.rows;
                        let taskbar_hwnd_for_click = Rc::clone(&taskbar_hwnd_identity);
                        let taskbar_hwnd_for_hover = Rc::clone(&taskbar_hwnd_identity);
                        let active_preview_for_click = Rc::clone(&active_preview_hwnd);
                        let active_preview_for_hover = Rc::clone(&active_preview_hwnd);
                        let active_preview_for_context = Rc::clone(&active_preview_hwnd);
                        let hover_preview_for_context = Rc::clone(&hover_preview_controller);
                        let active_preview_for_gesture = Rc::clone(&active_preview_hwnd);
                        let hover_preview_for_gesture = Rc::clone(&hover_preview_controller);
                        let flyout_window_for_gesture = Rc::clone(&flyout_window_for_context_seed);
                        let flyout_window_for_context =
                            Rc::clone(&flyout_window_for_context_seed);
                        let mut view = TaskbarView {
                        accessible_root_name: "SuperTaskbar".into(),
                        layout: TaskbarLayout::calculate(
                            production_taskbar_settings.rows,
                            taskbar_monitor.dpi_x,
                            width as f32,
                            &[],
                            &[],
                        ),
                        tasks: taskbar_tasks,
                        status: status(status_for_taskbar.borrow().snapshot()),
                        system_snapshot: status_for_taskbar.borrow().snapshot().cloned(),
                        system_flyout: None,
                        notification_area: NotificationAreaModel::default(),
                        overlays: taskbar_overlays,
                        reduce_motion,
                        show_labels: production_taskbar_settings.show_labels,
                        search_mode: production_taskbar_settings.search_mode,
                        show_task_view: production_taskbar_settings.show_task_view,
                        alignment: production_taskbar_settings.alignment,
                        locked: production_taskbar_settings.locked,
                        tweaks: production_taskbar_settings.tweaks,
                        last_wheel: Rc::default(),
                        callbacks: Some(TaskbarCallbacks {
                            area_gesture: Some(Rc::new(move |gesture, _| {
                                match gesture {
                                    TaskbarAreaGesture::SwitchWindow { forward } => switch_window_by_wheel(
                                        forward,
                                        area_settings.borrow().taskbar.tweaks.wheel_skips_minimized,
                                    ),
                                    TaskbarAreaGesture::Empty(EmptyAreaAction::TaskManager) => {
                                        trace_action(if platform_win::common::taskbar::launch_task_manager().is_ok() {
                                            "taskbar:task-manager-launched"
                                        } else {
                                            "taskbar:task-manager-rejected"
                                        });
                                    }
                                    TaskbarAreaGesture::Empty(EmptyAreaAction::ToggleAutoHide) => {
                                        let mut next = area_settings.borrow().clone();
                                        next.taskbar.auto_hide = !next.taskbar.auto_hide;
                                        let saved = area_store.borrow_mut().save(&area_target, &next);
                                        match saved {
                                            Ok(saved) => {
                                                *area_settings.borrow_mut() = saved;
                                                platform_win::common::taskbar::request_taskbar_refresh();
                                                trace_action("taskbar:auto-hide-toggled");
                                            }
                                            Err(error) => report_error("taskbar:auto-hide-save", error),
                                        }
                                    }
                                    // The taskbar carries out the other choices itself.
                                    TaskbarAreaGesture::Empty(_) => {}
                                }
                            })),
                            reorder_task: Some(Rc::new(move |source, target, after| {
                                if !move_task_button(source, target, after) {
                                    return None;
                                }
                                trace_action("taskbar:task-moved");
                                let mut next = pin_order_settings.borrow().clone();
                                let pins = arranged_pins(&next.taskbar.pins);
                                if pins != next.taskbar.pins {
                                    next.taskbar.pins = pins;
                                    match pin_order_store.borrow_mut().save(&pin_order_target, &next) {
                                        Ok(saved) => {
                                            *pin_order_settings.borrow_mut() = saved;
                                            trace_action("taskbar:pin-order-saved");
                                        }
                                        Err(error) => report_error("taskbar:pin-order-save", error),
                                    }
                                }
                                platform_win::common::taskbar::request_taskbar_refresh();
                                Some(arranged_task_buttons())
                            })),
                            task_gesture: Some(Rc::new(move |stable_id, gesture, app| match gesture {
                                TaskGesture::NewInstanceElevated => {
                                    launch_task_elevated(stable_id, app.background_executor());
                                }
                                TaskGesture::WindowMenu => {
                                    // An open preview would take the focus and close the menu.
                                    hover_preview_for_gesture.borrow_mut().cancel();
                                    if let Some(preview) = flyout_window_for_gesture.borrow_mut().take() {
                                        let _ = preview.handle.update(app, |_, window, _| window.remove_window());
                                    }
                                    active_preview_for_gesture.set(0);
                                    show_task_window_menu(stable_id);
                                }
                                TaskGesture::Activate | TaskGesture::Minimize | TaskGesture::Close => {
                                    apply_task_gesture(stable_id, gesture, &minimized_shelf_for_gesture);
                                }
                                TaskGesture::DragLeave => {
                                    let mut hovered = task_drag_hover.borrow_mut();
                                    if hovered.0 == stable_id {
                                        hovered.0.clear();
                                        hovered.1 += 1;
                                    }
                                }
                                TaskGesture::DragEnter => {
                                    let token = {
                                        let mut hovered = task_drag_hover.borrow_mut();
                                        if hovered.0 == stable_id {
                                            return;
                                        }
                                        *hovered = (stable_id.to_owned(), hovered.1 + 1);
                                        hovered.1
                                    };
                                    let hovered = Rc::clone(&task_drag_hover);
                                    let stable_id = stable_id.to_owned();
                                    let background = app.background_executor().clone();
                                    let async_app = app.to_async();
                                    app.foreground_executor()
                                        .spawn(async move {
                                            background
                                                .timer(Duration::from_millis(TASK_DRAG_ACTIVATE_MS))
                                                .await;
                                            let _ = async_app.try_update(|app| {
                                                if *hovered.borrow() != (stable_id.clone(), token)
                                                    || !app.has_active_drag()
                                                    || !group_window_ids(&stable_id).is_empty()
                                                {
                                                    return;
                                                }
                                                let activated = platform_win::common::taskbar::apply_switchable_window_action(
                                                    &stable_id,
                                                    platform_win::common::taskbar::WindowAction::RestoreAndActivate,
                                                );
                                                trace_action(if activated.is_ok() {
                                                    "task:drag-hover-activated"
                                                } else {
                                                    "task:drag-hover-rejected"
                                                });
                                            });
                                        })
                                        .detach();
                                }
                            })),
                            start_context: Some(Rc::new(move |_| open_start_context_menu(active_catalog))),
                            start: Rc::new(move |invocation, app| {
                                guard_ui_action("start", || {
                                trace_action("start");
                                let started = std::env::var_os("SUPERDESKTOP_ACTION_TRACE")
                                    .is_some()
                                    .then(Instant::now);
                                let existing_start = *start_window_for_taskbar.borrow();
                                if let Some(existing) = existing_start {
                                    if existing
                                        .update(app, |view, window, cx| {
                                            match invocation {
                                                LauncherInvocation::ToggleStart => {
                                                    view.flush_window_size(window);
                                                    window.remove_window();
                                                }
                                                LauncherInvocation::FocusSearch => {
                                                    view.focus_search(window, cx);
                                                }
                                            }
                                        })
                                        .is_ok()
                                    {
                                        if invocation == LauncherInvocation::ToggleStart {
                                            *start_window_for_taskbar.borrow_mut() = None;
                                            #[cfg(target_os = "linux")]
                                            platform_win::common::popup_focus::restore();
                                            trace_action("start:closed");
                                        } else {
                                            trace_action("start:search-focused");
                                        }
                                        return;
                                    }
                                    *start_window_for_taskbar.borrow_mut() = None;
                                }
                                // The click or Super press that took the focus from Start
                                // and closed it must not open it again.
                                #[cfg(target_os = "linux")]
                                if invocation == LauncherInvocation::ToggleStart
                                    && platform_win::common::popup_focus::closed_on_focus_loss_recently()
                                {
                                    trace_action("start:toggle-after-focus-loss");
                                    return;
                                }
                                let Some(start_monitor) = current_taskbar_monitor(&start_monitor) else {
                                    return;
                                };
                                let catalog = start_search_for_taskbar.settings_catalog();
                                let search = start_search_for_taskbar.clone();
                                let dismiss_slot = Rc::clone(&start_window_for_taskbar);
                                let snapshot = {
                                    let settings = start_persisted_settings.borrow();
                                    StartSnapshot {
                                        initialized: settings.start.initialized,
                                        pinned_ids: settings.start.pinned_ids.clone(),
                                        recent_ids: settings.start.recent_ids.clone(),
                                    }
                                };
                                let persist_store = Rc::clone(&start_settings_store);
                                let persist_target = Rc::clone(&start_settings_target);
                                let persist_settings = Rc::clone(&start_persisted_settings);
                                let taskbar_pin_store = Rc::clone(&start_settings_store);
                                let taskbar_pin_target = Rc::clone(&start_settings_target);
                                let taskbar_pin_settings = Rc::clone(&start_persisted_settings);
                                let taskbar_pins_for_read = Rc::clone(&start_persisted_settings);
                                let resize_store = Rc::clone(&start_settings_store);
                                let resize_target = Rc::clone(&start_settings_target);
                                let resize_settings = Rc::clone(&start_persisted_settings);
                                let (start_alignment, start_categories, start_taskbar_rows,
                                     start_width, start_height, edge) = {
                                    let settings = start_persisted_settings.borrow();
                                    (
                                        settings.taskbar.alignment,
                                        settings.taskbar.start_categories,
                                        settings.taskbar.rows,
                                        settings.start.width_dip,
                                        settings.start.height_dip,
                                        settings.taskbar.edge,
                                    )
                                };
                                let resize_monitor = if edge == TaskbarEdge::Top {
                                    reflect_monitor_for_top_edge(&start_monitor)
                                } else {
                                    start_monitor.clone()
                                };
                                let start_limits = start_window_size_limits(
                                    &resize_monitor,
                                    shell,
                                    start_taskbar_rows,
                                );
                                let resize_limits = StartResizeLimits {
                                    minimum_width: start_limits.minimum.width.round() as u16,
                                    minimum_height: start_limits.minimum.height.round() as u16,
                                    maximum_width: start_limits.maximum.width.round() as u16,
                                    maximum_height: start_limits.maximum.height.round() as u16,
                                };
                                let mut options = options_at_taskbar_edge(&start_monitor, edge, |monitor| start_options(
                                    monitor,
                                    shell,
                                    start_taskbar_rows,
                                    start_alignment,
                                    start_width,
                                    start_height,
                                ));
                                if hidden_start_verification {
                                    options.show = start_placement_verification;
                                    options.focus = false;
                                }
                                #[cfg(target_os = "linux")]
                                if !hidden_start_verification {
                                    platform_win::common::popup_focus::begin();
                                }
                                let start_opened_at = Instant::now();
                                let opened = app.open_window(options, move |window, cx| {
                                    if !hidden_start_verification {
                                        #[cfg(target_os = "linux")]
                                        if let Err(error) = hwnd(window).map_err(str::to_owned)
                                            .and_then(platform_win::common::popup_focus::manage)
                                        {
                                            report_error("start:manage", error);
                                        }
                                        window.activate_window();
                                    }
                                    let dismiss_slot = Rc::clone(&dismiss_slot);
                                    cx.new(move |cx| {
                                        let activation_executor = cx.background_executor().clone();
                                        let mut view = StartView::new(
                                            catalog,
                                            snapshot.clone(),
                                            StartActions {
                                                search,
                                                activate: Rc::new(move |command| {
                                                    #[cfg(target_os = "linux")]
                                                    platform_win::common::popup_focus::forget();
                                                    activate_start_command(command, &activation_executor);
                                                }),
                                                dismiss: Rc::new(move |window, _| {
                                                    // The window manager may still be settling the focus
                                                    // from the key or click that opened Start.
                                                    #[cfg(target_os = "linux")]
                                                    if !window.is_window_active()
                                                        && start_opened_at.elapsed() < Duration::from_millis(600)
                                                    {
                                                        window.activate_window();
                                                        trace_action("start:focus-reclaimed");
                                                        return;
                                                    }
                                                    // Windows reports the new window as inactive
                                                    // for a moment while it comes to the front.
                                                    #[cfg(not(target_os = "linux"))]
                                                    if !window.is_window_active()
                                                        && start_opened_at.elapsed() < Duration::from_millis(400)
                                                    {
                                                        return;
                                                    }
                                                    #[cfg(target_os = "linux")]
                                                    if window.is_window_active() {
                                                        platform_win::common::popup_focus::restore();
                                                    } else {
                                                        platform_win::common::popup_focus::note_closed_on_focus_loss();
                                                    }
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                    trace_action("start:closed");
                                                }),
                                                persist: Rc::new(move |snapshot| {
                                                    let mut settings = persist_settings.borrow().clone();
                                                    settings.start.initialized = snapshot.initialized;
                                                    settings.start.pinned_ids = snapshot.pinned_ids.clone();
                                                    settings.start.recent_ids = snapshot.recent_ids.clone();
                                                    match persist_store.borrow_mut().save(&persist_target, &settings) {
                                                        Ok(saved) => {
                                                            *persist_settings.borrow_mut() = saved;
                                                            trace_action("start:snapshot-persisted");
                                                        }
                                                        Err(_) => trace_action("start:snapshot-persist-failed"),
                                                    }
                                                }),
                                                power: Rc::new(move |action| {
                                                    let action = match action {
                                                        StartPowerAction::SignOut => platform_win::common::power::SessionPowerAction::SignOut,
                                                        StartPowerAction::Restart => platform_win::common::power::SessionPowerAction::Restart,
                                                        StartPowerAction::ShutDown => platform_win::common::power::SessionPowerAction::ShutDown,
                                                    };
                                                    match platform_win::common::power::confirm_and_execute(action) {
                                                        Ok(true) => trace_action("start:power-accepted"),
                                                        Ok(false) => trace_action("start:power-cancelled"),
                                                        Err(_) => trace_action("start:power-failed"),
                                                    }
                                                }),
                                                resize: Rc::new(move |width, height| {
                                                    let normalized = normalized_start_window_size(
                                                        &resize_monitor,
                                                        shell,
                                                        start_taskbar_rows,
                                                        Some(width),
                                                        Some(height),
                                                    );
                                                    let width = normalized.width.round() as u16;
                                                    let height = normalized.height.round() as u16;
                                                    let mut settings = resize_settings.borrow().clone();
                                                    if settings.start.width_dip == Some(width)
                                                        && settings.start.height_dip == Some(height)
                                                    {
                                                        trace_action("start:size-unchanged");
                                                        return true;
                                                    }
                                                    settings.start.width_dip = Some(width);
                                                    settings.start.height_dip = Some(height);
                                                    match resize_store.borrow_mut().save(&resize_target, &settings) {
                                                        Ok(saved) => {
                                                            *resize_settings.borrow_mut() = saved;
                                                            trace_action("start:size-persisted");
                                                            true
                                                        }
                                                        Err(_) => {
                                                            trace_action("start:size-persist-failed");
                                                            false
                                                        }
                                                    }
                                                }),
                                                resize_limits,
                                            },
                                            cx,
                                        ).with_categories(start_categories)
                                        .with_render_probe(start_render_probe)
                                        .with_taskbar_pinning(StartTaskbarPinActions {
                                            contains: Rc::new(move |executable| {
                                                taskbar_pins_for_read.borrow().taskbar.pins.iter().any(|pin| {
                                                    pin.eq_ignore_ascii_case(executable)
                                                })
                                            }),
                                            set_pinned: Rc::new(move |executable, pinned| {
                                                let saved = set_taskbar_application_pin(
                                                    &mut taskbar_pin_store.borrow_mut(),
                                                    &taskbar_pin_target,
                                                    &mut taskbar_pin_settings.borrow_mut(),
                                                    executable,
                                                    pinned,
                                                );
                                                trace_action(if saved {
                                                    "start:taskbar-pin-persisted"
                                                } else {
                                                    "start:taskbar-pin-persist-failed"
                                                });
                                            }),
                                        });
                                        if started.is_some() {
                                            view = view.with_icon_batch_observer(Rc::new(|batch| {
                                                match batch {
                                                    StartIconBatch::Requested(count) => {
                                                        trace_action(&format!("start:icon-batch:{count}"));
                                                    }
                                                    StartIconBatch::Ready(count) => {
                                                        trace_action(&format!("start:icon-batch-ready:{count}"));
                                                    }
                                                }
                                            }));
                                        }
                                        view.load_catalog(snapshot, move || {
                                            if let Some(started) = started {
                                                trace_action(&format!(
                                                    "start:catalog-ready-us:{}",
                                                    started.elapsed().as_micros()
                                                ));
                                            }
                                        }, cx);
                                        view.attach_resize_observers(window, cx);
                                        view
                                    })
                                });
                                match opened {
                                    Ok(handle) => {
                                        // GPUI draws the first scene before open_window returns.
                                        if let Some(started) = started {
                                            trace_action(&format!(
                                                "start:first-draw-us:{}",
                                                started.elapsed().as_micros()
                                            ));
                                            if let Ok(view) = handle.read(app) {
                                                trace_action(&format!(
                                                    "start:first-draw-icons:{}",
                                                    view.ready_icon_count()
                                                ));
                                                trace_action(&format!(
                                                    "start:first-draw-items:{}",
                                                    view.search_results().len()
                                                ));
                                            }
                                        }
                                        // X11 only gives keyboard focus to a mapped window, and
                                        // the pop-up is mapped after its builder ran.
                                        #[cfg(target_os = "linux")]
                                        if !hidden_start_verification {
                                            let _ = handle.update(app, |_, window, _| window.activate_window());
                                        }
                                        *start_window_for_taskbar.borrow_mut() = Some(handle);
                                        trace_action("start:owned-opened");
                                    }
                                    Err(error) => report_error("start:open", error),
                                }
                                });
                            }),
                            show_desktop: Rc::new(move |_| {
                                run_show_desktop_cycle(
                                    &show_desktop_session_for_taskbar,
                                    &minimized_shelf_for_taskbar,
                                )
                            }),
                            task_view: Rc::new(move |app| {
                                let existing_task_view = *task_view_window_for_taskbar.borrow();
                                if let Some(existing) = existing_task_view {
                                    if existing
                                        .update(app, |_, window, _| window.remove_window())
                                        .is_ok()
                                    {
                                        *task_view_window_for_taskbar.borrow_mut() = None;
                                        trace_action("task-view:closed");
                                        return;
                                    }
                                    *task_view_window_for_taskbar.borrow_mut() = None;
                                }
                                let Some(task_view_monitor) = current_taskbar_monitor(&task_view_monitor) else {
                                    return;
                                };
                                let model = observed_task_view_model(live_desktop_catalog());
                                let dismiss_slot = Rc::clone(&task_view_window_for_taskbar);
                                let opened = app.open_window(
                                    task_view_options(&task_view_monitor),
                                    move |window, cx| {
                                        window.activate_window();
                                        let dismiss_slot = Rc::clone(&dismiss_slot);
                                        cx.new(move |cx| {
                                            TaskViewSurface::new(
                                                model,
                                                Rc::new(apply_task_view_effect),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                    trace_action("task-view:closed");
                                                }),
                                                live_desktop_catalog(),
                                                cx,
                                            )
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    *task_view_window_for_taskbar.borrow_mut() = Some(handle);
                                    trace_action("task-view:opened");
                                }
                            }),
                            task: Rc::new(move |stable_id, _, _, app| {
                                if let Some(application) = pinned_application(stable_id) {
                                    if task_pins.borrow().taskbar.pins.iter().any(|pin| {
                                        pin.eq_ignore_ascii_case(application)
                                    }) {
                                        open_pinned_application(application, app.background_executor());
                                    }
                                    return;
                                }
                                let group_ids = group_window_ids(stable_id);
                                if group_ids.len() <= 1 {
                                    activate_task(stable_id, &minimized_shelf_for_task);
                                    return;
                                }
                                let group_click = task_pins.borrow().taskbar.tweaks.group_click;
                                if group_click != TaskGroupClick::Previews
                                    && activate_group_window(&group_ids, group_click)
                                {
                                    return;
                                }
                                let Some(flyout_monitor) = current_taskbar_monitor(&flyout_monitor) else {
                                    return;
                                };
                                open_task_preview(
                                    stable_id,
                                    app,
                                    &flyout_window_for_taskbar,
                                    &flyout_monitor,
                                    previews_enabled_for_click,
                                    Rc::clone(&hover_preview_for_click),
                                    taskbar_hwnd_for_click.get(),
                                    Rc::clone(&active_preview_for_click),
                                    preview_owned_shell_for_click,
                                    preview_taskbar_rows_for_click,
                                    TaskbarEdge::from_top(preview_top_edge_for_click.load(Ordering::Acquire)),
                                    PreviewOpenSource::Click,
                                );
                            }),
                            launch_task: Rc::new(move |executable, app| {
                                use platform_win::common::desktop::{
                                    AssociationAdmission, launch_desktop_application,
                                };

                                let executable = PathBuf::from(executable);
                                app.background_executor()
                                    .spawn(async move {
                                        let launched = matches!(
                                            launch_desktop_application(&executable),
                                            Ok(AssociationAdmission::Launched)
                                        );
                                        trace_action(if launched {
                                            "task:new-instance-launched"
                                        } else {
                                            "task:new-instance-rejected"
                                        });
                                    })
                                    .detach();
                            }),
                            #[cfg(windows)]
                            open_task_files: Some(Rc::new(move |executable, paths, app| {
                                let executable = PathBuf::from(executable);
                                let paths = paths.to_vec();
                                app.background_executor().spawn(async move {
                                    open_dropped_task_paths(&executable, &paths);
                                }).detach();
                            })),
                            #[cfg(not(windows))]
                            open_task_files: None,
                            task_hover: Rc::new(move |stable_id, hovered, app| {
                                if !previews_enabled_for_hover || pinned_application(stable_id).is_some() {
                                    return;
                                }
                                if hovered {
                                    let Some(flyout_hover_monitor) = current_taskbar_monitor(&flyout_hover_monitor) else {
                                        return;
                                    };
                                    trace_action("task-preview:hover-enter");
                                    let token = hover_preview_for_task
                                        .borrow_mut()
                                        .enter_task(stable_id.to_owned());
                                    schedule_preview_open(
                                        app,
                                        stable_id.to_owned(),
                                        Rc::clone(&hover_preview_for_task),
                                        Rc::clone(&flyout_window_for_hover),
                                        flyout_hover_monitor,
                                        true,
                                        taskbar_hwnd_for_hover.get(),
                                        Rc::clone(&active_preview_for_hover),
                                        preview_owned_shell_for_hover,
                                        preview_taskbar_rows_for_hover,
                                        Arc::clone(&preview_top_edge_for_hover),
                                        token,
                                    );
                                } else {
                                    trace_action("task-preview:hover-leave");
                                    let token = hover_preview_for_task
                                        .borrow_mut()
                                        .leave_task(stable_id);
                                    schedule_preview_close(
                                        app,
                                        Rc::clone(&hover_preview_for_task),
                                        Rc::clone(&flyout_window_for_hover),
                                        Rc::clone(&active_preview_for_hover),
                                        token,
                                    );
                                }
                            }),
                            task_context: Rc::new(move |stable_id, app| {
                                trace_action("taskbar:jump-list-requested");
                                hover_preview_for_context.borrow_mut().cancel();
                                if let Some(preview) = flyout_window_for_context.borrow_mut().take() {
                                    let _ = preview.handle.update(app, |_, window, _| window.remove_window());
                                }
                                active_preview_for_context.set(0);
                                trace_action("task-preview:context-cancelled");
                                let existing_jump_list = *jump_list_window_for_taskbar.borrow();
                                if let Some(existing) = existing_jump_list {
                                    if existing
                                        .update(app, |_, window, _| window.remove_window())
                                        .is_ok()
                                    {
                                        *jump_list_window_for_taskbar.borrow_mut() = None;
                                        return;
                                    }
                                    *jump_list_window_for_taskbar.borrow_mut() = None;
                                }
                                let invoke_minimized_shelf =
                                    Rc::clone(&minimized_shelf_for_jump_list);
                                let Some(jump_list_monitor) = current_taskbar_monitor(&jump_list_monitor) else {
                                    return;
                                };
                                let pinned_path = pinned_application(stable_id);
                                let windows = if pinned_path.is_some() {
                                    Vec::new()
                                } else {
                                    let Ok(windows) = snapshot_task_windows() else {
                                        return;
                                    };
                                    windows
                                };
                                let selected_ids = {
                                    let group = group_window_ids(stable_id);
                                    if group.is_empty() {
                                        task_hwnd(stable_id).into_iter().collect::<Vec<_>>()
                                    } else {
                                        group
                                    }
                                };
                                let Some(application_id) = pinned_path.map(str::to_owned).or_else(|| {
                                    windows
                                        .iter()
                                        .find(|window| selected_ids.contains(&window.hwnd_identity))
                                        .map(|window| window.application_identity.clone())
                                })
                                else {
                                    return;
                                };
                                let application_windows = windows
                                    .iter()
                                    .filter(|window| {
                                        window.application_identity == application_id
                                            && window.visible
                                            && !window.tool_window
                                            && !window.cloaked
                                            && !window.owned_transient
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>();
                                let target_window = windows
                                    .iter()
                                    .find(|window| selected_ids.contains(&window.hwnd_identity))
                                    .cloned();
                                let pinned = jump_persisted_settings
                                    .borrow()
                                    .taskbar
                                    .pins
                                    .iter()
                                    .any(|pin| pin.eq_ignore_ascii_case(&application_id));
                                if pinned_path.is_some() && !pinned {
                                    return;
                                }
                                let mut local = taskbar_local_commands(
                                    pinned,
                                    target_window.as_ref().map(|window| window.minimized),
                                    application_windows.len(),
                                );
                                if !pinned && !platform_win::common::desktop::is_desktop_executable_path(Path::new(&application_id)) {
                                    local.retain(|command| command.id.0 != "local:taskbar-pin");
                                }
                                let model = query_jump_list(&jump_list_provider, &application_id, local);
                                let jump_entry_count = model.entries().len();
                                let jump_group_count = model
                                    .groups()
                                    .values()
                                    .filter(|entries| !entries.is_empty())
                                    .count();
                                let jump_anchor_x = physical_cursor_position().ok().map(|(x, _)| x);
                                        let dismiss_slot = Rc::clone(&jump_list_window_for_taskbar);
                                        let minimized_shelf_for_action =
                                            Rc::clone(&invoke_minimized_shelf);
                                let invoke_store = Rc::clone(&jump_settings_store);
                                let invoke_target = Rc::clone(&jump_settings_target);
                                let invoke_settings = Rc::clone(&jump_persisted_settings);
                                let invoke_application = application_id.clone();
                                let launch_executor = app.background_executor().clone();
                                let jump_topmost = Rc::new(Cell::new(false));
                                let jump_topmost_for_open = Rc::clone(&jump_topmost);
                                let popup_edge = jump_persisted_settings.borrow().taskbar.edge;
                                let opened = app.open_window(
                                    options_at_taskbar_edge(&jump_list_monitor, popup_edge, |monitor| {
                                        jump_list_options(
                                            monitor,
                                            shell,
                                            jump_list_taskbar_rows,
                                            jump_anchor_x,
                                            jump_entry_count,
                                            jump_group_count,
                                        )
                                    }),
                                    move |window, cx| {
                                        window.activate_window();
                                        jump_topmost_for_open.set(promote_owned_context_popup(
                                            window,
                                            "taskbar:jump-list",
                                        ));
                                        let dismiss_slot = Rc::clone(&dismiss_slot);
                                        cx.new(move |cx| {
                                            JumpListView::new(
                                                model,
                                                Rc::new(move |command| {
                                                    let minimizing = command.id.0
                                                        == "local:taskbar-minimize";
                                                    let apply_target = |action| {
                                                        target_window.as_ref().is_some_and(|target| {
                                                            platform_win::common::taskbar::apply_window_action_to_owned_identity(
                                                                target.hwnd_identity,
                                                                target.process_id,
                                                                &target.window_identity,
                                                                action,
                                                            )
                                                            .is_ok()
                                                        })
                                                    };
                                                    let completed = match command.id.0.as_str() {
                                                        "local:taskbar-minimize" => apply_target(
                                                            platform_win::common::taskbar::WindowAction::Minimize,
                                                        ),
                                                        "local:taskbar-maximize" => apply_target(
                                                            platform_win::common::taskbar::WindowAction::Maximize,
                                                        ),
                                                        "local:taskbar-close-window" => apply_target(
                                                            platform_win::common::taskbar::WindowAction::Close,
                                                        ),
                                                        "local:taskbar-open" => {
                                                            open_pinned_application(&invoke_application, &launch_executor);
                                                            true
                                                        }
                                                        "local:taskbar-pin" => set_taskbar_application_pin(
                                                            &mut invoke_store.borrow_mut(),
                                                            &invoke_target,
                                                            &mut invoke_settings.borrow_mut(),
                                                            &invoke_application,
                                                            !pinned,
                                                        ),
                                                        "local:taskbar-close-all" => application_windows.iter().all(|target| {
                                                            platform_win::common::taskbar::apply_window_action_to_owned_identity(
                                                                target.hwnd_identity,
                                                                target.process_id,
                                                                &target.window_identity,
                                                                platform_win::common::taskbar::WindowAction::Close,
                                                            )
                                                            .is_ok()
                                                        }),
                                                        _ => activate_jump_command(command),
                                                    };
                                                    if minimizing && completed {
                                                        reconcile_minimized_window_shelf_snapshot(
                                                            &minimized_shelf_for_action,
                                                        );
                                                    }
                                                    trace_action(if completed {
                                                        "taskbar:jump-list-action-succeeded"
                                                    } else {
                                                        "taskbar:jump-list-action-rejected"
                                                    });
                                                }),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                }),
                                                window,
                                                cx,
                                            )
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    if jump_topmost.get() {
                                        *jump_list_window_for_taskbar.borrow_mut() = Some(handle);
                                        trace_action("taskbar:jump-list-opened");
                                    } else {
                                        let _ = handle.update(app, |_, window, _| {
                                            window.remove_window()
                                        });
                                    }
                                }
                            }),
                            taskbar_context: Rc::new(move |anchor, app| {
                                let context_leases = Rc::clone(&context_leases);
                                let existing_context = *context_window_for_taskbar.borrow();
                                if let Some(existing) = existing_context {
                                    let _ = existing.update(app, |_, window, _| window.remove_window());
                                    *context_window_for_taskbar.borrow_mut() = None;
                                }
                                let context_slot = Rc::clone(&context_window_for_taskbar);
                                let owner = Rc::clone(&settings_owner);
                                let settings_slot = Rc::clone(&settings_window_for_context);
                                let performance_slot = Rc::clone(&performance_window_for_context);
                                let settings_monitor = Arc::clone(&context_monitor);
                                let Some(context_monitor) = current_taskbar_monitor(&context_monitor) else {
                                    return;
                                };
                                let settings_store = Rc::clone(&context_settings_store);
                                let settings_target = Rc::clone(&context_settings_target);
                                let live_settings = Rc::clone(&context_persisted_settings);
                                let context_show_desktop = Rc::clone(&show_desktop_session_for_context);
                                let context_minimized_shelf = Rc::clone(&minimized_shelf_for_context);
                                let context_rows = live_settings.borrow().taskbar.rows;
                                let context_topmost = Rc::new(Cell::new(false));
                                let context_topmost_for_open = Rc::clone(&context_topmost);
                                let popup_edge = live_settings.borrow().taskbar.edge;
                                let opened = app.open_window(
                                    options_at_taskbar_edge(&context_monitor, popup_edge, |monitor| {
                                        taskbar_context_options(
                                            monitor,
                                            shell,
                                            context_rows,
                                            anchor,
                                        )
                                    }),
                                    move |window, cx| {
                                        window.activate_window();
                                        context_topmost_for_open.set(promote_owned_context_popup(
                                            window,
                                            "taskbar:context",
                                        ));
                                        let dismiss_slot = Rc::clone(&context_slot);
                                        let settings_slot_for_action = Rc::clone(&settings_slot);
                                        let monitor_for_action = Arc::clone(&settings_monitor);
                                        let store_for_action = Rc::clone(&settings_store);
                                        let target_for_action = Rc::clone(&settings_target);
                                        let live_for_action = Rc::clone(&live_settings);
                                        let context_show_desktop_for_action = Rc::clone(&context_show_desktop);
                                        let context_minimized_shelf_for_action = Rc::clone(&context_minimized_shelf);
                                        let context_settings = live_for_action.borrow().taskbar.clone();
                                        cx.new(move |cx| {
                                            TaskbarContextView::new(
                                                context_settings.locked,
                                                context_settings.search_mode,
                                                context_settings.show_task_view,
                                                Rc::new(move |command, app| match command {
                                                    TaskbarContextCommand::CycleSearchMode
                                                    | TaskbarContextCommand::ToggleTaskView
                                                    | TaskbarContextCommand::ToggleLockTaskbar => {
                                                        let mut updated =
                                                            live_for_action.borrow().clone();
                                                        let changed = apply_taskbar_context_setting(
                                                            &mut updated.taskbar,
                                                            command,
                                                        );
                                                        debug_assert!(changed);
                                                        match store_for_action
                                                            .borrow_mut()
                                                            .save(&target_for_action, &updated)
                                                        {
                                                            Ok(saved) => {
                                                                *live_for_action.borrow_mut() =
                                                                    saved;
                                                                platform_win::common::taskbar::request_taskbar_refresh();
                                                                trace_action(match command {
                                                                    TaskbarContextCommand::CycleSearchMode => "taskbar:search-mode-cycled",
                                                                    TaskbarContextCommand::ToggleTaskView => "taskbar:task-view-toggled",
                                                                    _ => "taskbar:lock-toggled",
                                                                });
                                                            }
                                                            Err(_) => trace_action(
                                                                "taskbar:context-setting-save-rejected",
                                                            ),
                                                        }
                                                    }
                                                    TaskbarContextCommand::CascadeWindows
                                                    | TaskbarContextCommand::StackWindows
                                                    | TaskbarContextCommand::SideBySideWindows => {
                                                        if let Some(monitor) = current_taskbar_monitor(&monitor_for_action) {
                                                            arrange_monitor_windows(command, &monitor);
                                                        }
                                                    }
                                                    TaskbarContextCommand::ShowDesktop => {
                                                        run_show_desktop_cycle(
                                                            &context_show_desktop_for_action,
                                                            &context_minimized_shelf_for_action,
                                                        );
                                                        trace_action("taskbar:context-show-desktop");
                                                    }
                                                    TaskbarContextCommand::OpenTaskManager => {
                                                        trace_action(if platform_win::common::taskbar::launch_task_manager().is_ok() {
                                                            "taskbar:task-manager-launched"
                                                        } else {
                                                            "taskbar:task-manager-rejected"
                                                        });
                                                    }
                                                    TaskbarContextCommand::OpenSystemPerformance => {
                                                        if let Some(monitor) =
                                                            current_taskbar_monitor(&monitor_for_action)
                                                        {
                                                            open_system_performance(app, &performance_slot, &monitor, live_desktop_catalog(), true);
                                                        }
                                                    }
                                                    TaskbarContextCommand::OpenTaskbarSettings => {
                                                        let existing_settings = *settings_slot_for_action.borrow();
                                                        if let Some(existing) = existing_settings {
                                                            if existing.update(app, |_, window, _| window.activate_window()).is_ok() {
                                                                trace_action("taskbar:settings-activated");
                                                                return;
                                                            }
                                                            *settings_slot_for_action.borrow_mut() = None;
                                                        }
                                                        let Some(monitor_for_action) = current_taskbar_monitor(&monitor_for_action) else {
                                                            return;
                                                        };
                                                        let initial = live_for_action.borrow().clone();
                                                        let save_store = Rc::clone(&store_for_action);
                                                        let save_target = Rc::clone(&target_for_action);
                                                        let save_live = Rc::clone(&live_for_action);
                                                        let settings_dismiss_slot = Rc::clone(&settings_slot_for_action);
                                                        let tray_owner = Rc::clone(&owner);
                                                        let settings_dismiss_slot_for_view = Rc::clone(&settings_dismiss_slot);
                                                        let settings_opened = app.open_window(
                                                            taskbar_settings_options(&monitor_for_action),
                                                            move |window, cx| {
                                                                window.activate_window();
                                                                cx.new(move |cx| TaskbarSettingsView::new(
                                                                    initial,
                                                                    Rc::new(move |effect, app| {
                                                                        match effect {
                                                                            effect @ (TaskbarSettingsEffect::Save { .. }
                                                                                | TaskbarSettingsEffect::SaveAppearance { .. }
                                                                                | TaskbarSettingsEffect::SaveReduceMotion { .. }
                                                                                | TaskbarSettingsEffect::SaveLocale { .. }) => {
                                                                                let mut updated = save_live.borrow().clone();
                                                                                effect.apply_to(&mut updated)?;
                                                                                match save_store.borrow_mut().save(&save_target, &updated) {
                                                                                    Ok(saved) => {
                                                                                        if platform_win::common::appearance::set_desktop_appearance_preferences(saved.theme, saved.accessibility.high_contrast) {
                                                                                            app.refresh_windows();
                                                                                        }
                                                                                        if saved.locale != save_live.borrow().locale {
                                                                                            reset_live_desktop_catalog();
                                                                                            app.refresh_windows();
                                                                                            trace_action("taskbar:settings-locale-changed");
                                                                                        }
                                                                                        *save_live.borrow_mut() = saved.clone();
                                                                                        platform_win::common::taskbar::request_taskbar_refresh();
                                                                                        trace_action("taskbar:settings-saved");
                                                                                        Ok(saved)
                                                                                    }
                                                                                    Err(_) => Err("Taskbar settings could not be saved".into()),
                                                                                }
                                                                            }
                                                                            TaskbarSettingsEffect::OpenOtherTrayIcons => {
                                                                                let handle = (*tray_owner.borrow())
                                                                                    .ok_or_else(|| "Taskbar is unavailable".to_owned())?;
                                                                                let (open_overflow, icons) = handle.update(app, |view, _, _| {
                                                                                    let callback = view.callbacks.as_ref().map(|callbacks| {
                                                                                        Rc::clone(&callbacks.notification_overflow)
                                                                                    });
                                                                                    (callback, view.notification_area.accessible_nodes())
                                                                                }).map_err(|error| error.to_string())?;
                                                                                let open_overflow = open_overflow
                                                                                    .ok_or_else(|| "Notification area is unavailable".to_owned())?;
                                                                                open_overflow(icons, app);
                                                                                let current = save_live.borrow();
                                                                                trace_action("taskbar:settings-overflow-requested");
                                                                                Ok(current.clone())
                                                                            }
                                                                            TaskbarSettingsEffect::OpenRelated(id) => {
                                                                                let opened = match id {
                                                                                    TaskbarSettingId::DateTime => platform_win::common::desktop::open_date_time_settings(),
                                                                                    TaskbarSettingId::Notifications => platform_win::common::desktop::open_notifications_settings(),
                                                                                    _ => return Err("Unknown related setting".into()),
                                                                                };
                                                                                opened.map_err(|_| "Could not open Windows settings".to_owned())?;
                                                                                let current = save_live.borrow();
                                                                                trace_action(match id {
                                                                                    TaskbarSettingId::DateTime => "taskbar:settings-date-time-requested",
                                                                                    _ => "taskbar:settings-notifications-requested",
                                                                                });
                                                                                Ok(current.clone())
                                                                            }
                                                                        }
                                                                    }),
                                                                    Rc::new(move |window, _| {
                                                                        window.remove_window();
                                                                        *settings_dismiss_slot_for_view.borrow_mut() = None;
                                                                    }),
                                                                    cx,
                                                                )
                                                                .with_catalog(live_desktop_catalog()))
                                                            },
                                                        );
                                                        if let Ok(handle) = settings_opened {
                                                            *settings_dismiss_slot.borrow_mut() = Some(handle);
                                                            trace_action("taskbar:settings-opened");
                                                        }
                                                    }
                                                    TaskbarContextCommand::ReturnToDefaultExplorer if owns_session => {
                                                        match return_to_default_shell() {
                                                            Ok(_) => {
                                                                trace_action("explorer-return:verified");
                                                                app.quit();
                                                            }
                                                            Err(error) => report_error(
                                                                "explorer-return",
                                                                error,
                                                            ),
                                                        }
                                                    }
                                                    TaskbarContextCommand::RestoreWindowsTaskbar if beside_explorer => {
                                                        if let Err(error) = unregister_taskbar_startup() {
                                                            report_error("taskbar:startup-unregister", error);
                                                        }
                                                        for lease in context_leases.borrow_mut().iter_mut() {
                                                            lease.teardown();
                                                        }
                                                        trace_action("taskbar:windows-taskbar-restored");
                                                        app.quit();
                                                    }
                                                    TaskbarContextCommand::ClosePreview if mode == TaskbarSessionMode::Preview => {
                                                        trace_action("taskbar:preview-closed");
                                                        app.quit();
                                                    }
                                                    TaskbarContextCommand::ReturnToDefaultExplorer
                                                    | TaskbarContextCommand::RestoreWindowsTaskbar
                                                    | TaskbarContextCommand::ClosePreview => {}
                                                }),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                }),
                                                window,
                                                cx,
                                            )
                                            .with_session_mode(mode)
                                            .with_catalog(live_desktop_catalog())
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    if context_topmost.get() {
                                        *context_window_for_taskbar.borrow_mut() = Some(handle);
                                        trace_action("taskbar:context-opened");
                                    } else {
                                        let _ = handle.update(app, |_, window, _| {
                                            window.remove_window()
                                        });
                                    }
                                }
                            }),
                            resize_rows: Rc::new(move |rows, window, _| {
                                let Some(taskbar_resize_monitor) = current_taskbar_monitor(&taskbar_resize_monitor) else {
                                    return false;
                                };
                                let rows = rows.clamp(1, 3);
                                let current = taskbar_resize_settings.borrow().clone();
                                if current.taskbar.rows != rows {
                                    if current.taskbar.locked {
                                        trace_action("taskbar:resize-locked");
                                        return false;
                                    }
                                    let mut updated = current;
                                    updated.taskbar.rows = rows;
                                    match taskbar_resize_store
                                        .borrow_mut()
                                        .save(&taskbar_resize_target, &updated)
                                    {
                                        Ok(saved) => {
                                            *taskbar_resize_settings.borrow_mut() = saved;
                                            platform_win::common::taskbar::request_taskbar_refresh();
                                            *taskbar_resize_settle.borrow_mut() =
                                                Some(Instant::now() + Duration::from_millis(350));
                                            trace_action("taskbar:resize-saved");
                                            return false;
                                        }
                                        Err(_) => {
                                            trace_action("taskbar:resize-save-rejected");
                                            return false;
                                        }
                                    }
                                }
                                if taskbar_resize_settle
                                    .borrow()
                                    .is_some_and(|deadline| Instant::now() < deadline)
                                {
                                    return false;
                                }
                                let edge = taskbar_resize_settings.borrow().taskbar.edge;
                                let geometry = taskbar_physical_geometry_at(
                                    &taskbar_resize_monitor,
                                    shell,
                                    rows,
                                    edge,
                                );
                                let Ok(raw) = hwnd(window) else {
                                    trace_action("taskbar:resize-hwnd-rejected");
                                    return false;
                                };
                                if configure_and_show_taskbar_window(
                                    raw,
                                    geometry.left,
                                    geometry.top,
                                    geometry.width,
                                    geometry.height,
                                )
                                .is_err()
                                {
                                    trace_action("taskbar:resize-snap-rejected");
                                    return false;
                                }
                                if shell && !taskbar_resize_settings.borrow().taskbar.auto_hide {
                                    let mut leases = taskbar_resize_leases.borrow_mut();
                                    let Some(lease) =
                                        leases.iter_mut().find(|lease| lease.owns_window(raw))
                                    else {
                                        trace_action("taskbar:resize-lease-missing");
                                        return false;
                                    };
                                    if lease.appbar_registered() {
                                        if lease
                                            .reserve_taskbar_edge(
                                            ScreenRect {
                                                left: taskbar_resize_monitor.bounds.left,
                                                top: taskbar_resize_monitor.bounds.top,
                                                right: taskbar_resize_monitor.bounds.right,
                                                bottom: taskbar_resize_monitor.bounds.bottom,
                                            },
                                            geometry.height,
                                            edge,
                                        )
                                            .is_err()
                                        {
                                            trace_action("taskbar:resize-appbar-rejected");
                                            return false;
                                        }
                                        trace_action("taskbar:resize-appbar-synced");
                                    } else {
                                        trace_action("taskbar:resize-owned-workarea-synced");
                                    }
                                }
                                *taskbar_resize_settle.borrow_mut() = None;
                                trace_action("taskbar:resize-applied");
                                true
                            }),
                            notification: Rc::new(move |key, kind| {
                                send_notification_event(
                                    &notification_client_for_taskbar,
                                    key,
                                    kind,
                                )
                            }),
                            notification_overflow: Rc::new(move |nodes, app| {
                                if let Some(open) = notification_overflow_window_for_taskbar
                                    .borrow_mut()
                                    .take()
                                {
                                    let _ = open.update(app, |_, window, _| window.remove_window());
                                    trace_action("notification:overflow-closed");
                                    return;
                                }
                                let Some(notification_overflow_monitor) = current_taskbar_monitor(&notification_overflow_monitor) else {
                                    return;
                                };
                                let dismiss_slot =
                                    Rc::clone(&notification_overflow_window_for_taskbar);
                                let event_client = Rc::clone(&notification_client_for_overflow);
                                let popup_edge = notification_overflow_settings.borrow().taskbar.edge;
                                let opened = app.open_window(
                                    options_at_taskbar_edge(&notification_overflow_monitor, popup_edge, |monitor| {
                                        notification_overflow_options(
                                            monitor,
                                            shell,
                                            nodes.len(),
                                            notification_overflow_settings.borrow().taskbar.rows,
                                        )
                                    }),
                                    move |window, cx| {
                                        window.activate_window();
                                        let dismiss_slot = Rc::clone(&dismiss_slot);
                                        cx.new(move |cx| {
                                            NotificationOverflowView::new(
                                                nodes,
                                                Rc::new(move |key, kind| {
                                                    send_notification_event(
                                                        &event_client,
                                                        key,
                                                        kind,
                                                    );
                                                }),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                    trace_action(
                                                        "notification:overflow-dismissed",
                                                    );
                                                }),
                                                window,
                                                cx,
                                            )
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    *notification_overflow_window_for_taskbar.borrow_mut() =
                                        Some(handle);
                                    trace_action("notification:owned-overflow-opened");
                                }
                            }),
                            system_status: Rc::new(move |action, app| {
                                apply_system_status_action(
                                    action,
                                    app,
                                    &status_commands_for_taskbar,
                                    &start_window_for_status,
                                );
                            }),
                            system_flyout: Rc::new(move |kind, app| {
                                if let Some((_, _, handle)) =
                                    system_context_window_for_flyout.borrow_mut().take()
                                {
                                    let _ = handle.update(app, |_, window, _| window.remove_window());
                                    trace_action("status:context-dismissed-for-flyout");
                                }
                                if let Some((open_kind, handle)) =
                                    system_flyout_window_for_taskbar.borrow_mut().take()
                                {
                                    let _ = handle.update(app, |_, window, _| {
                                        window.remove_window();
                                    });
                                    if open_kind == kind {
                                        trace_action("status:flyout-closed");
                                        return;
                                    }
                                }
                                let Some(system_flyout_monitor) = current_taskbar_monitor(&system_flyout_monitor) else {
                                    return;
                                };
                                if kind == SystemFlyoutKind::NetworkPower {
                                    apply_system_status_action(
                                        SystemStatusAction::RefreshWifi,
                                        app,
                                        &system_flyout_commands,
                                        &system_flyout_start,
                                    );
                                }
                                let snapshot = system_flyout_status.borrow().snapshot().cloned();
                                let notifications =
                                    notification_snapshot_for_center.borrow().clone();
                                let flyout_status = status(snapshot.as_ref());
                                let input_profile_count = snapshot
                                    .as_ref()
                                    .and_then(|snapshot| match &snapshot.input {
                                        StatusAvailability::Available(input) => {
                                            Some(input.profiles.len())
                                        }
                                        _ => None,
                                    })
                                    .unwrap_or(1);
                                let audio_devices = snapshot
                                    .as_ref()
                                    .and_then(|snapshot| match &snapshot.audio {
                                        StatusAvailability::Available(audio) => {
                                            Some((audio.outputs.len(), audio.inputs.len()))
                                        }
                                        _ => None,
                                    })
                                    .unwrap_or((0, 0));
                                let action_commands = system_flyout_commands.clone();
                                let action_start = Rc::clone(&system_flyout_start);
                                let center_client = Rc::clone(&notification_client_for_center);
                                let center_snapshot = Rc::clone(&notification_snapshot_for_center);
                                let dismiss_slot =
                                    Rc::clone(&system_flyout_window_for_taskbar);
                                let presentation = system_flyout_presentation(live_desktop_catalog(), app.window_appearance());
                                let taskbar_rows =
                                    system_flyout_settings.borrow().taskbar.rows;
                                let popup_edge = system_flyout_settings.borrow().taskbar.edge;
                                let opened = app.open_window(
                                    options_at_taskbar_edge(&system_flyout_monitor, popup_edge, |monitor| {
                                        system_flyout_options(
                                            monitor,
                                            shell,
                                            kind,
                                            input_profile_count,
                                            audio_devices,
                                            notifications
                                                .as_ref()
                                                .map_or(0, |snapshot| snapshot.notifications.len()),
                                            taskbar_rows,
                                        )
                                    }),
                                    move |window, cx| {
                                        window.activate_window();
                                        let dismiss_slot = Rc::clone(&dismiss_slot);
                                        cx.new(move |cx| {
                                            SystemFlyoutView::new(
                                                kind,
                                                snapshot,
                                                flyout_status,
                                                notifications,
                                                presentation,
                                                Rc::new(move |action, app| {
                                                    apply_system_status_action(
                                                        action,
                                                        app,
                                                        &action_commands,
                                                        &action_start,
                                                    );
                                                }),
                                                Rc::new(|page| {
                                                    match platform_win::common::desktop::launch_settings_uri(page.uri()) {
                                                        Ok(()) => trace_action("status:windows-settings-launched"),
                                                        Err(error) => report_error("status:windows-settings", format!("{page:?}: {error:?}")),
                                                    }
                                                }),
                                                Rc::new(move |action, _| {
                                                    let result = match action {
                                                        NotificationCenterAction::Dismiss {
                                                            notification_id,
                                                            expected_generation,
                                                        } => center_client
                                                            .borrow_mut()
                                                            .dismiss_notification(
                                                                notification_id,
                                                                expected_generation,
                                                                Duration::from_millis(750),
                                                            ),
                                                        NotificationCenterAction::ClearAll {
                                                            expected_generation,
                                                        } => center_client
                                                            .borrow_mut()
                                                            .clear_notifications(
                                                                expected_generation,
                                                                Duration::from_millis(750),
                                                            ),
                                                    }
                                                    .map_err(ToOwned::to_owned);
                                                    if let Ok(snapshot) = &result {
                                                        *center_snapshot.borrow_mut() =
                                                            Some(snapshot.clone());
                                                        trace_action(
                                                            "notification:center-reconciled",
                                                        );
                                                    } else {
                                                        trace_action(
                                                            "notification:center-action-rejected",
                                                        );
                                                    }
                                                    result
                                                }),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    *dismiss_slot.borrow_mut() = None;
                                                    trace_action("status:flyout-dismissed");
                                                }),
                                                window,
                                                cx,
                                            )
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    *system_flyout_window_for_taskbar.borrow_mut() =
                                        Some((kind, handle));
                                    trace_action("status:owned-flyout-opened");
                                } else {
                                    trace_action("status:flyout-open-failed");
                                }
                            }),
                            system_context: Rc::new(move |kind, anchor, app| {
                                if let Some((open_kind, _, handle)) =
                                    system_context_window_for_taskbar.borrow_mut().take()
                                {
                                    let _ = handle.update(app, |_, window, _| window.remove_window());
                                    if open_kind == kind {
                                        trace_action("status:context-closed");
                                        return;
                                    }
                                }
                                if let Some((_, handle)) =
                                    system_flyout_window_for_context.borrow_mut().take()
                                {
                                    let _ = handle.update(app, |_, window, _| window.remove_window());
                                    trace_action("status:flyout-dismissed-for-context");
                                }
                                let Some(system_context_monitor) = current_taskbar_monitor(&system_context_monitor) else {
                                    return;
                                };
                                let generation = system_context_generation_for_taskbar
                                    .get()
                                    .saturating_add(1);
                                system_context_generation_for_taskbar.set(generation);
                                let dismiss_slot = Rc::clone(&system_context_window_for_taskbar);
                                let action_commands = system_context_commands.clone();
                                let action_start = Rc::clone(&system_context_start);
                                let system_context_topmost = Rc::new(Cell::new(false));
                                let system_context_topmost_for_open =
                                    Rc::clone(&system_context_topmost);
                                let popup_edge = system_context_settings.borrow().taskbar.edge;
                                let opened = app.open_window(
                                    options_at_taskbar_edge(&system_context_monitor, popup_edge, |monitor| {
                                        system_control_context_options(
                                            monitor,
                                            shell,
                                            system_context_settings.borrow().taskbar.rows,
                                            anchor,
                                            kind,
                                        )
                                    }),
                                    move |window, cx| {
                                        window.activate_window();
                                        system_context_topmost_for_open.set(
                                            promote_owned_context_popup(
                                                window,
                                                "status:context",
                                            ),
                                        );
                                        let dismiss_slot = Rc::clone(&dismiss_slot);
                                        cx.new(move |cx| {
                                            SystemControlContextView::new(
                                                kind,
                                                Rc::new(move |command, app| match command {
                                                    SystemControlContextCommand::LanguagePreferences => {
                                                        apply_system_status_action(
                                                            SystemStatusAction::OpenLanguagePreferences,
                                                            app,
                                                            &action_commands,
                                                            &action_start,
                                                        );
                                                        trace_action("status:input-context-language-preferences");
                                                    }
                                                    SystemControlContextCommand::OpenVolumeMixer => {
                                                        trace_action(if platform_win::common::taskbar::open_volume_mixer().is_ok() {
                                                            "status:volume-mixer-launched"
                                                        } else {
                                                            "status:volume-mixer-rejected"
                                                        });
                                                    }
                                                    SystemControlContextCommand::OpenSoundSettings => {
                                                        trace_action(if platform_win::common::taskbar::open_sound_settings().is_ok() {
                                                            "status:sound-settings-launched"
                                                        } else {
                                                            "status:sound-settings-rejected"
                                                        });
                                                    }
                                                }),
                                                Rc::new(move |window, _| {
                                                    window.remove_window();
                                                    let is_current = dismiss_slot
                                                        .borrow()
                                                        .as_ref()
                                                        .is_some_and(|(_, current, _)| *current == generation);
                                                    if is_current {
                                                        *dismiss_slot.borrow_mut() = None;
                                                    }
                                                    trace_action("status:context-dismissed");
                                                }),
                                                window,
                                                cx,
                                            )
                                        })
                                    },
                                );
                                if let Ok(handle) = opened {
                                    if system_context_topmost.get() {
                                        *system_context_window_for_taskbar.borrow_mut() =
                                            Some((kind, generation, handle));
                                        trace_action(match kind {
                                            SystemControlContextKind::Input => "status:input-context-opened",
                                            SystemControlContextKind::Volume => "status:volume-context-opened",
                                        });
                                    } else {
                                        let _ = handle.update(app, |_, window, _| {
                                            window.remove_window()
                                        });
                                    }
                                } else {
                                    trace_action("status:context-open-failed");
                                }
                            }),
                            rendered: Rc::new(trace_rendered_frame),
                        }),
                        keyboard_focus: focus_handle,
                        resize_subscription: None,
                    };
                    view.attach_resize_observer(window, cx);
                    view
                    })
                });
                let taskbar = taskbar.map_err(|_| "taskbar-window-open")?;
                if let Some(error) = factory_error.borrow_mut().take() {
                    stop_taskbar_reveal_worker(&auto_hide_worker_stop, &auto_hide_worker_handle);
                    let _ = taskbar.update(cx, |_, window, _| window.remove_window());
                    return Err(error);
                }
                *taskbar_for_settings.borrow_mut() = Some(taskbar);
                let hold_start = Rc::clone(&start_window);
                let hold_task_flyout = Rc::clone(&flyout_window);
                let hold_jump_list = Rc::clone(&jump_list_window);
                let hold_task_view = Rc::clone(&task_view_window);
                let hold_notification_overflow = Rc::clone(&notification_overflow_window);
                let hold_system_flyout = Rc::clone(&system_flyout_window);
                let visibility_hold: Rc<dyn Fn() -> bool> = Rc::new(move || {
                    hold_start.borrow().is_some()
                        || hold_task_flyout.borrow().is_some()
                        || hold_jump_list.borrow().is_some()
                        || hold_task_view.borrow().is_some()
                        || hold_notification_overflow.borrow().is_some()
                        || hold_system_flyout.borrow().is_some()
                        || auto_hide_resize_settle.borrow().is_some()
                });
                let auto_hide = (!hidden_start_verification || monitor_discovery_verification).then(|| TaskbarAutoHideRuntime {
                    monitor: Arc::clone(&auto_hide_monitor),
                    state: auto_hide_state,
                    enabled: auto_hide_enabled,
                    visibility_hold,
                    fast_hidden: auto_hide_fast_hidden,
                    fast_enabled: auto_hide_fast_enabled,
                    fast_rows: auto_hide_fast_rows,
                    top_edge: auto_hide_top_edge,
                    stop_reveal_worker: auto_hide_worker_stop,
                    reveal_worker: auto_hide_worker_handle,
                    restore_appbar: Rc::new(Cell::new(false)),
                });
                let detached_start = Rc::clone(&start_window);
                let detached_system_flyout = Rc::clone(&system_flyout_window);
                let detached_task_preview = Rc::clone(&flyout_window);
                let detached_task_view = Rc::clone(&task_view_window);
                let dismiss_popups = Box::new(move |app: &mut App| {
                    let start = detached_start.borrow_mut().take();
                    if let Some(start) = start {
                        let _ = start.update(app, |view, window, _| {
                            view.flush_window_size(window);
                            window.remove_window();
                        });
                        trace_action("start:closed-on-monitor-detach");
                    }
                    detached_hover_preview.borrow_mut().cancel();
                    detached_preview_hwnd.set(0);
                    let other_popups: [Option<gpui::AnyWindowHandle>; 6] = [
                        detached_task_preview.borrow_mut().take().map(|preview| preview.handle.into()),
                        jump_list_window.borrow_mut().take().map(Into::into),
                        detached_task_view.borrow_mut().take().map(Into::into),
                        notification_overflow_window.borrow_mut().take().map(Into::into),
                        detached_system_flyout.borrow_mut().take().map(|(_, window)| window.into()),
                        system_context_window.borrow_mut().take().map(|(_, _, window)| window.into()),
                    ];
                    for popup in other_popups.into_iter().flatten() {
                        let _ = popup.update(app, |_, window, _| window.remove_window());
                    }
                });
                Ok(LiveTaskbar {
                    monitor_name: taskbar_monitor_name,
                    monitor: auto_hide_monitor,
                    handle: taskbar,
                    auto_hide,
                    start: start_window,
                    task_view: task_view_window,
                    show_desktop: Rc::clone(&show_desktop_session),
                    task_preview: flyout_window,
                    hover_preview: live_hover_preview,
                    active_preview_hwnd: live_preview_hwnd,
                    system_flyout: system_flyout_window,
                    dismiss_popups,
                })
            };
            if verification_surface.as_deref() != Some("desktop") && !idle_desktop_verification {
                let all_monitors = !monitor_discovery_verification
                    && persisted_settings.borrow().taskbar.all_monitors;
                for monitor in snapshot.monitors.iter().filter(|monitor| all_monitors || monitor.primary) {
                    match open_taskbar(
                        cx, monitor.clone(), initial_tasks.for_monitor(&monitor.device_name).to_vec(), true,
                    ) {
                        Ok(taskbar) => live_taskbars.borrow_mut().push(taskbar),
                        Err(error) => {
                            *init_error.borrow_mut() = Some(error);
                            break;
                        }
                    }
                    if hidden_start_verification {
                        break;
                    }
                }
            }
            if idle_taskbar_verification
                && live_taskbars.borrow().is_empty()
                && init_error.borrow().is_none()
            {
                *init_error.borrow_mut() = Some("taskbar-idle-no-taskbars");
            }
            trace_action(&format!("taskbar:owned-surfaces:{}", live_taskbars.borrow().len()));
            if let Some(error) = init_error.borrow_mut().take() {
                trace_action(&format!("taskbar:init-error:{error}"));
                *terminal_for_app.borrow_mut() = Some(Err(error));
                cx.quit();
                return;
            }
            if let Ok(locale) = std::env::var("SUPERDESKTOP_LOCALE") {
                trace_action(&format!("locale:{locale}"));
            }
            let appearance = taskbar_ui::desktop_appearance(cx.window_appearance());
            trace_action(&format!("theme:{}", appearance.as_str()));
            let first_taskbar = live_taskbars.borrow().first().map(|surface| {
                (surface.handle, Rc::clone(&surface.start))
            });
            if start_latency_verification && let Some((taskbar, ref start_slot)) = first_taskbar {
                let start_slot = Rc::clone(start_slot);
                let background = cx.background_executor().clone();
                let foreground = cx.foreground_executor().clone();
                let application = cx.to_async();
                foreground
                    .spawn(async move {
                        background.timer(Duration::from_secs(1)).await;
                        for step in 0..20 {
                            let result = application.try_update(|app| {
                                let callback = taskbar
                                    .update(app, |view, _, _| {
                                        view.callbacks
                                            .as_ref()
                                            .map(|callbacks| Rc::clone(&callbacks.start))
                                    })
                                    .ok()
                                    .flatten()
                                    .ok_or("missing launcher callback")?;
                                callback(LauncherInvocation::ToggleStart, app);
                                if start_placement_verification && step % 2 == 0 {
                                    let taskbar_hwnd = taskbar.update(app, |_, window, _| hwnd(window))
                                        .map_err(|_| "could not read taskbar window")??;
                                    let start = (*start_slot.borrow()).ok_or("missing Start window")?;
                                    let start_hwnd = start.update(app, |_, window, _| hwnd(window))
                                        .map_err(|_| "could not read Start window")??;
                                    let (_, bar_top, _, bar_height) = owned_window_client_rect(taskbar_hwnd)
                                        .map_err(|_| "could not read taskbar placement")?;
                                    let (_, start_top, _, start_height) = owned_window_client_rect(start_hwnd)
                                        .map_err(|_| "could not read Start placement")?;
                                    trace_action(&format!(
                                        "start:anchored-bounds:{bar_top}:{}:{start_top}:{}",
                                        bar_top + bar_height,
                                        start_top + start_height,
                                    ));
                                }
                                Ok::<(), &str>(())
                            });
                            if !matches!(result, Ok(Ok(()))) {
                                report_error("start:latency-verification", "could not invoke launcher");
                                return;
                            }
                            let delay = if step == 0 {
                                Duration::from_millis(2_500)
                            } else {
                                Duration::from_millis(250)
                            };
                            background.timer(delay).await;
                        }
                        trace_action("start:latency-verification-complete");
                    })
                    .detach();
            }

            if performance_verification
                && let Some(monitor) = snapshot.monitors.iter().find(|monitor| monitor.primary)
            {
                open_system_performance(cx, &system_performance_window, monitor, live_desktop_catalog(), false);
                let first = *system_performance_window.borrow();
                open_system_performance(cx, &system_performance_window, monitor, live_desktop_catalog(), false);
                let reused = *system_performance_window.borrow();
                if let (Some(first), Some(reused)) = (first, reused)
                    && first.window_id() == reused.window_id()
                {
                    let background = cx.background_executor().clone();
                    let application = cx.to_async();
                    cx.foreground_executor().spawn(async move {
                        background.timer(Duration::from_millis(1700)).await;
                        let overview = application.try_update(|app| {
                            first.update(app, |view, _, cx| {
                                let available = view.has_measurements();
                                view.show_process_memory(cx);
                                available
                            })
                        });
                        if !matches!(overview, Ok(Ok(true))) {
                            return;
                        }
                        background.timer(Duration::from_millis(1500)).await;
                        let processes = application.try_update(|app| {
                            first.update(app, |view, _, cx| {
                                let paused = view.overview_sampling_paused() && view.has_process_memory(cx);
                                view.show_disk_usage(cx);
                                paused
                            })
                        });
                        if !matches!(processes, Ok(Ok(true))) {
                            return;
                        }
                        trace_action("performance:overview-paused-in-process-memory");
                        background.timer(Duration::from_millis(1500)).await;
                        let disks = application.try_update(|app| {
                            first.update(app, |view, _, cx| {
                                let available = view.overview_sampling_paused() && view.has_disk_usage(cx);
                                if available {
                                    trace_action("performance:disk-capacity-read");
                                    trace_action("performance:overview-paused-in-disk-usage");
                                }
                                view.show_process_memory(cx);
                                let cached_processes = view.has_process_memory(cx);
                                view.show_disk_usage(cx);
                                let cached_disks = view.has_disk_usage(cx);
                                if cached_processes && cached_disks {
                                    trace_action("performance:detail-tabs-reused");
                                }
                                view.show_overview(cx);
                                available && cached_processes && cached_disks && !view.has_measurements()
                            })
                        });
                        if !matches!(disks, Ok(Ok(true))) {
                            return;
                        }
                        background.timer(Duration::from_millis(1700)).await;
                        let resumed = application.try_update(|app| {
                            first.update(app, |view, window, _| {
                                let available = view.has_measurements();
                                window.remove_window();
                                available
                            })
                        });
                        if matches!(resumed, Ok(Ok(true))) {
                            trace_action("performance:overview-resumed");
                            background.timer(Duration::from_millis(120)).await;
                            if matches!(application.try_update(|app| first.update(app, |_, _, _| ())), Ok(Err(_))) {
                                trace_action("performance:verification-complete");
                            }
                        }
                    }).detach();
                }
            }

            if (indexed_search_verification || known_folder_verification || packaged_app_verification)
                && let Some(surface) = live_taskbars.borrow().first()
            {
                let shortcut = if known_folder_verification {
                    std::env::var_os("USERPROFILE")
                        .and_then(|profile| PathBuf::from(profile).join("Downloads").canonicalize().ok())
                        .and_then(|path| path.into_os_string().into_string().ok())
                        .map(|path| StartShortcutVerification {
                            query: "下載".into(),
                            command: format!("folder:{path}"),
                            marker: "start:known-folder-result-ms",
                        })
                } else if packaged_app_verification {
                    std::env::var("SUPERDESKTOP_VERIFICATION_PACKAGED_NAME").ok().zip(
                        std::env::var("SUPERDESKTOP_VERIFICATION_PACKAGED_AUMID").ok()
                    ).map(|(query, aumid)| StartShortcutVerification {
                        query,
                        command: format!("packaged:{aumid}"),
                        marker: "start:packaged-result-ms",
                    })
                } else {
                    None
                };
                if (known_folder_verification || packaged_app_verification) && shortcut.is_none() {
                    report_error("start:search-verification", "fixture shortcut is missing");
                } else {
                    let expected_application = indexed_search_verification
                        .then(|| std::env::var_os("SUPERDESKTOP_VERIFICATION_APP_SHORTCUT"))
                        .flatten();
                    let application_command = expected_application
                        .as_ref()
                        .and_then(|path| PathBuf::from(path).canonicalize().ok())
                        .and_then(|path| path.into_os_string().into_string().ok())
                        .map(|path| format!("open:{path}"));
                    if expected_application.is_some() && application_command.is_none() {
                        report_error("start:indexed-search-verification", "fixture application shortcut is missing");
                    } else {
                        run_start_search_verification(
                            cx, Rc::clone(&surface.start), surface.handle, shortcut, application_command,
                        );
                    }
                }
            }
            if monitor_discovery_verification
                && let Some(primary) = snapshot.monitors.iter().find(|monitor| monitor.primary)
            {
                let taskbar_settings = persisted_settings.borrow().taskbar.clone();
                if let Err(error) = verify_discovered_taskbar(
                    cx, &live_taskbars, primary, &initial_tasks, &open_taskbar,
                    &leases, &taskbar_settings,
                ) {
                    report_error("taskbar:monitor-discovery-verification", error);
                }
            }

            let transfer_handles = desktop_handles.clone();
            if !transfer_handles.is_empty() && !state_matrix {
                let transfer_background = cx.background_executor().clone();
                let transfer_foreground = cx.foreground_executor().clone();
                let transfer_app = cx.to_async();
                let transfer_snapshot = Arc::clone(&desktop_transfers.snapshot);
                let transfer_operations = Rc::clone(&desktop_operations);
                transfer_foreground
                    .spawn(async move {
                        let mut presented_status = None;
                        let mut retry = false;
                        loop {
                            if retry {
                                if transfer_changes.is_closed() {
                                    break;
                                }
                                transfer_background.timer(Duration::from_millis(50)).await;
                            } else if transfer_changes.recv().await.is_err() {
                                break;
                            }
                            retry = false;
                            let (status, terminals, refresh) = {
                                let Ok(mut snapshot) = transfer_snapshot.lock() else {
                                    break;
                                };
                                let terminals = std::mem::take(&mut snapshot.terminals);
                                let refresh = std::mem::take(&mut snapshot.refresh_pending);
                                (snapshot.status.clone(), terminals, refresh)
                            };
                            for (correlation_id, terminal) in terminals {
                                let _ = transfer_operations
                                    .borrow_mut()
                                    .terminal(correlation_id, terminal);
                            }
                            if !refresh && status == presented_status {
                                continue;
                            }
                            match transfer_app.try_update(|app| {
                                for handle in &transfer_handles {
                                    let _ = handle.update(app, |view, _, cx| {
                                        view.set_transfer_status(status.clone());
                                        if refresh {
                                            view.refresh_authoritative();
                                            trace_action("desktop:transfer-reconciled");
                                        }
                                        cx.notify();
                                    });
                                }
                            }) {
                                Ok(()) => presented_status = status,
                                Err(error) => {
                                    if refresh && let Ok(mut snapshot) = transfer_snapshot.lock() {
                                        snapshot.refresh_pending = true;
                                    }
                                    retry = true;
                                    report_error("desktop:transfer-update", error);
                                }
                            }
                        }
                    })
                    .detach();
            }

            if first_taskbar.is_some() && !state_matrix && !hidden_start_verification {
                let auto_hide_app = cx.to_async();
                let auto_hide_taskbars = Rc::clone(&live_taskbars);
                let auto_hide_settings = Rc::clone(&persisted_settings);
                let auto_hide_attention = Rc::clone(&attention_runtime);
                let auto_hide_context = Rc::clone(&taskbar_context_window);
                let auto_hide_settings_window = Rc::clone(&taskbar_settings_window);
                let auto_hide_leases = Rc::clone(&leases);
                let auto_hide_epoch = Instant::now();
                let reconcile_auto_hide = move || {
                    let requested = auto_hide_settings.borrow().taskbar.auto_hide;
                    if !auto_hide_taskbars.borrow().iter().any(|surface| {
                        surface.auto_hide.as_ref().is_some_and(|runtime| {
                            runtime.needs_reconciliation(requested)
                        })
                    }) {
                        return;
                    }
                    let settings = auto_hide_settings.borrow().taskbar.clone();
                    let attention_hold = !auto_hide_attention
                        .borrow()
                        .active_windows()
                        .is_empty();
                    let context_open = auto_hide_context.borrow().is_some();
                    let settings_open = auto_hide_settings_window.borrow().is_some();
                    if let Err(error) = auto_hide_app.try_update(|app| {
                        for surface in auto_hide_taskbars.borrow().iter() {
                            let Some(runtime) = &surface.auto_hide else {
                                continue;
                            };
                            if !runtime.needs_reconciliation(requested) {
                                continue;
                            }
                            let _ = surface.handle.update(app, |view, window, _| {
                                reconcile_taskbar_auto_hide(
                                    runtime,
                                    shell,
                                    &settings,
                                    attention_hold,
                                    context_open,
                                    settings_open,
                                    &auto_hide_leases,
                                    view,
                                    window,
                                    auto_hide_epoch,
                                );
                            });
                        }
                    }) {
                        report_error("taskbar:auto-hide-update", error);
                    }
                };

                let refresh_background = cx.background_executor().clone();
                let refresh_foreground = cx.foreground_executor().clone();
                let refresh_app = cx.to_async();
                let refresh_status_reconciler = Rc::clone(&status_reconciler);
                let refresh_status_commands = status_commands.clone();
                let refresh_hotkey_start_window =
                    Rc::new(RefCell::new(None::<gpui::WindowHandle<StartView>>));
                let refresh_taskbar_state_reconciler = Rc::clone(&taskbar_state_reconciler);
                let refresh_provider_batch = Arc::clone(&provider_refresh_batch);
                let refresh_taskbars = Rc::clone(&live_taskbars);
                let refresh_notification_snapshot = Rc::clone(&notification_snapshot);
                let refresh_notification_client = Rc::clone(&notification_client);
                let refresh_settings = Rc::clone(&persisted_settings);
                let refresh_task_icons = Rc::clone(&task_icon_cache);
                let refresh_task_icon_edge = Rc::clone(&task_icon_edge);
                let refresh_minimized_window_shelf = Rc::clone(&minimized_window_shelf);
                let refresh_attention = Rc::clone(&attention_runtime);
                let refresh_shell_hotkeys = Rc::clone(&shell_hotkeys);
                let refresh_taskbar_leases = Rc::clone(&leases);
                let refresh_native_taskbar = native_taskbar_for_app.clone();
                let mut task_monitors = admitted_taskbar_monitors(
                    snapshot.monitors.clone(),
                    persisted_settings.borrow().taskbar.all_monitors,
                );
                let refresh_alt_tab_window = Rc::clone(&alt_tab_window);
                refresh_foreground
                    .spawn(async move {
                        let notification_interval = Duration::from_millis(500);
                        let mut next_notification_refresh = Instant::now() + notification_interval;
                        let mut notification_presentation = NotificationPresentation::new(
                            refresh_notification_client.borrow().connection_generation(),
                            refresh_notification_snapshot.borrow().as_ref(),
                        );
                        let mut pending_notification = None;
                        let mut pending_superexplorer_focus = None::<PendingSuperExplorerFocus>;
                        let window_wake = taskbar_wake.clone();
                        let mut task_windows = TaskWindowInventory::subscribe_with_wake(move || {
                            let _ = window_wake.try_send(());
                        });
                        let mut task_inputs = None;
                        let mut tasks = TaskbarTasks::default();
                        let mut routing = None;
                        let mut use_monitor_routing = false;
                        let mut explorer_generation = refresh_native_taskbar
                            .as_ref()
                            .map_or(0, |native| native.explorer_generation());
                        let mut reregister_appbars = false;
                        #[cfg(not(target_os = "linux"))]
                        let mut last_foreign_foreground = None::<isize>;
                        let mut geometry_settle_until = None::<Instant>;
                        let mut repaired_work_areas = std::collections::HashMap::<String, _>::new();
                        let count = refresh_taskbars.borrow().len();
                        let mut last_monitor_geometries = vec![None::<TaskbarPhysicalGeometry>; count];
                        let mut applied_taskbar_visibility = vec![None::<(bool, Option<FullscreenMonitor>)>; count];
                        let mut next_monitor_refresh = Instant::now();
                        let mut monitor_update_pending = true;
                        let mut all_monitors = refresh_settings.borrow().taskbar.all_monitors;
                        let mut edge = refresh_settings.borrow().taskbar.edge;
                        let (local, until_next_second) = local_date_time_with_next_second();
                        let mut clock = TaskbarClock {
                            local,
                            next_sample: Instant::now() + until_next_second,
                        };
                        let mut next_flyout_refresh = Instant::now();
                        let trace_presentations =
                            std::env::var_os("SUPERDESKTOP_VERIFICATION_TRACE_PRESENTATION").is_some();
                        let mut presented_system_status = None;
                        let mut presented_settings = None;
                        let mut window_applications = WindowApplications::default();
                        let mut presented_fullscreen = None;
                        let mut presented_reduce_motion = None;
                        let mut presentation_pending = true;
                        let mut active_animations = false;
                        loop {
                            // Preview mode has no global keyboard hook. Allow the
                            // idle preview to wait longer, while window and provider
                            // changes can wake either mode before its fallback check.
                            let fast_refresh = owns_session
                                || active_animations
                                || refresh_settings.borrow().taskbar.auto_hide;
                            let fallback = Duration::from_millis(if fast_refresh { 50 } else { 250 });
                            let wait_started = Instant::now();
                            let earliest_refresh = wait_started + Duration::from_millis(25);
                            let fallback_deadline = wait_started + fallback;
                            let notification_deadline = refresh_notification_client.borrow()
                                .snapshot_deadline().unwrap_or(fallback_deadline);
                            let attention_deadline = if refresh_settings.borrow().accessibility.reduce_motion
                                || force_reduce_motion
                            {
                                None
                            } else {
                                refresh_attention.borrow().next_edge()
                            };
                            let flyout_open = refresh_taskbars.borrow().iter()
                                .any(|surface| surface.system_flyout.borrow().is_some());
                            let deadline = fallback_deadline
                                .min(task_windows.next_refresh_deadline())
                                .min(next_monitor_refresh)
                                .min(next_notification_refresh)
                                .min(clock.next_sample)
                                .min(notification_deadline)
                                .min(if flyout_open { next_flyout_refresh } else { fallback_deadline })
                                .min(attention_deadline.unwrap_or(fallback_deadline))
                                .max(earliest_refresh);
                            let signalled = {
                                let mut timer = std::pin::pin!(refresh_background.timer(
                                    deadline.saturating_duration_since(Instant::now()),
                                ));
                                let mut wake = std::pin::pin!(taskbar_wakes.recv());
                                poll_fn(|cx| {
                                    if !taskbar_wakes.is_closed()
                                        && matches!(wake.as_mut().poll(cx), std::task::Poll::Ready(Ok(())))
                                    {
                                        std::task::Poll::Ready(true)
                                    } else if timer.as_mut().poll(cx).is_ready() {
                                        std::task::Poll::Ready(false)
                                    } else {
                                        std::task::Poll::Pending
                                    }
                                }).await
                            };
                            // Native move/resize events can arrive faster than the
                            // taskbar needs to reconcile its inventory.
                            if let Some(remaining) = earliest_refresh.checked_duration_since(Instant::now()) {
                                refresh_background.timer(remaining).await;
                            }
                            if trace_presentations {
                                trace_action(if signalled {
                                    "taskbar:refresh-event"
                                } else {
                                    "taskbar:refresh-timer"
                                });
                            }
                            reconcile_auto_hide();
                            if let Some(hotkeys) = refresh_shell_hotkeys.as_ref() {
                                hotkeys.set_launcher_shortcut_enabled(
                                    refresh_settings.borrow().taskbar.launcher_shortcut_enabled,
                                );
                            }
                            let shell_hotkey_action = refresh_shell_hotkeys
                                .as_ref()
                                .as_ref()
                                .and_then(|hotkeys| hotkeys.take_requested());
                            if shell_hotkey_action
                                == Some(platform_win::common::shell_hotkey::ShellHotkeyAction::OpenExplorer)
                            {
                                trace_action("shell-hotkey:win-e");
                                pending_superexplorer_focus = request_superexplorer_foreground();
                            }
                            if let Some(pending) = pending_superexplorer_focus.as_ref() {
                                match focus_superexplorer_window(
                                    &pending.executable,
                                    Some(pending.process_id),
                                ) {
                                    Ok(true) => {
                                        trace_action("win-e:superexplorer-activated");
                                        pending_superexplorer_focus = None;
                                    }
                                    Ok(false) if Instant::now() >= pending.deadline => {
                                        report_error(
                                            "win-e:focus-timeout",
                                            "SuperExplorer window did not appear within 3 seconds",
                                        );
                                        pending_superexplorer_focus = None;
                                    }
                                    Ok(false) => {}
                                    Err(error) => {
                                        report_error("win-e:focus", error);
                                        pending_superexplorer_focus = None;
                                    }
                                }
                            }
                            let now = Instant::now();
                            let show_all_monitors = refresh_settings.borrow().taskbar.all_monitors;
                            if show_all_monitors != all_monitors {
                                all_monitors = show_all_monitors;
                                next_monitor_refresh = now;
                            }
                            let requested_edge = refresh_settings.borrow().taskbar.edge;
                            if requested_edge != edge {
                                edge = requested_edge;
                                last_monitor_geometries.fill(None);
                                next_monitor_refresh = now;
                            }
                            let display_events = take_owned_taskbar_display_events();
                            let appearance_changed = platform_win::common::appearance::take_system_appearance_change();
                            if display_events.resumed {
                                trace_action("taskbar:resumed");
                                refresh_status_commands.request_refresh();
                                next_notification_refresh = now;
                            }
                            if display_events.geometry_changed || display_events.resumed {
                                // Windows may move a taskbar HWND while changing the topology,
                                // even when its intended geometry did not change.
                                last_monitor_geometries.fill(None);
                                monitor_update_pending = true;
                                geometry_settle_until = Some(now + TASKBAR_GEOMETRY_SETTLE);
                                task_windows.invalidate(now);
                                next_monitor_refresh = now;
                            }
                            if let Some(native) = refresh_native_taskbar.as_ref()
                                && explorer_generation != native.explorer_generation()
                            {
                                explorer_generation = native.explorer_generation();
                                // Appbar registrations belong to the Explorer process that ended.
                                for lease in refresh_taskbar_leases.borrow_mut().iter_mut() {
                                    if lease.appbar_registered() {
                                        let _ = lease.remove_appbar();
                                        reregister_appbars = true;
                                    }
                                }
                                last_monitor_geometries.fill(None);
                                next_monitor_refresh = now;
                                trace_action("taskbar:explorer-replaced");
                            }
                            let mut layout_changed = false;
                            let refreshed_geometries = if now >= next_monitor_refresh {
                                // Windows keeps moving windows for a moment after a display
                                // change, so look again quickly until it has settled.
                                let settling = geometry_settle_until.is_some_and(|until| now < until);
                                if !settling {
                                    geometry_settle_until = None;
                                }
                                next_monitor_refresh = now
                                    + if settling {
                                        TASKBAR_GEOMETRY_SETTLE_INTERVAL
                                    } else {
                                        TASKBAR_MONITOR_RECONCILE_INTERVAL
                                    };
                                if !refresh_settings.borrow().taskbar.auto_hide {
                                    // Compare against the real window each time, not against
                                    // the last position this taskbar asked for.
                                    last_monitor_geometries.fill(None);
                                }
                                let taskbar_bounds_mode = taskbar_uses_monitor_bounds(
                                    shell,
                                    trusted_explorer_shell_present,
                                );
                                match snapshot_real_monitors() {
                                    Ok(snapshot) => {
                                        let next_icon_edge =
                                            task_icon_source_edge(&snapshot.monitors);
                                        if refresh_task_icon_edge.replace(next_icon_edge)
                                            != next_icon_edge
                                        {
                                            trace_action(&format!(
                                                "taskbar:icon-source-edge:{next_icon_edge}"
                                            ));
                                        }
                                        let monitors = admitted_taskbar_monitors(snapshot.monitors, all_monitors);
                                        if shell && taskbar_bounds_mode {
                                            let taskbar = refresh_settings.borrow().taskbar.clone();
                                            let reserved = !taskbar.auto_hide
                                                && refresh_taskbar_leases
                                                    .borrow()
                                                    .iter()
                                                    .any(ControlledShellCapability::appbar_registered);
                                            for monitor in &monitors {
                                                let geometry = taskbar_physical_geometry_at(
                                                    monitor,
                                                    true,
                                                    taskbar.rows,
                                                    edge,
                                                );
                                                if reserved
                                                    && work_area_misses_taskbar(monitor, geometry, edge)
                                                {
                                                    // Ask once for each wrong value; another docked
                                                    // bar may legitimately sit next to this one.
                                                    if repaired_work_areas
                                                        .insert(monitor.device_name.clone(), monitor.work_area.clone())
                                                        != Some(monitor.work_area.clone())
                                                    {
                                                        // Removing first makes Windows work the
                                                        // free space out again from scratch.
                                                        for lease in refresh_taskbar_leases
                                                            .borrow_mut()
                                                            .iter_mut()
                                                        {
                                                            let _ = lease.remove_appbar();
                                                        }
                                                        reregister_appbars = true;
                                                        trace_action("taskbar:work-area-repair");
                                                    }
                                                } else {
                                                    repaired_work_areas.remove(&monitor.device_name);
                                                }
                                            }
                                        }
                                        if beside_explorer
                                            && let Some(primary) = primary_taskbar_monitor(&monitors)
                                        {
                                            let geometry = taskbar_physical_geometry_at(
                                                primary,
                                                true,
                                                refresh_settings.borrow().taskbar.rows,
                                                edge,
                                            );
                                            place_compatibility_taskbar(
                                                geometry.left,
                                                geometry.top,
                                                geometry.width,
                                                geometry.height,
                                            );
                                        }
                                        let alt_tab_display_changed =
                                            primary_taskbar_monitor(&task_monitors) != primary_taskbar_monitor(&monitors);
                                        layout_changed = task_monitors != monitors;
                                        if layout_changed {
                                            task_monitors.clone_from(&monitors);
                                        }
                                        if trace_presentations && display_events.resumed {
                                            trace_action("taskbar:resume-monitors-enumerated");
                                        }
                                        if let Err(error) = refresh_app.try_update(|app| {
                                            if alt_tab_display_changed {
                                                close_alt_tab(app, &refresh_alt_tab_window, false);
                                            }
                                            open_discovered_taskbars(
                                                app,
                                                &refresh_taskbars,
                                                &monitors,
                                                &tasks,
                                                &open_taskbar,
                                            );
                                        }) {
                                            report_error("taskbar:monitor-open", error);
                                        }
                                        let names = refresh_taskbars
                                            .borrow()
                                            .iter()
                                            .map(|surface| surface.monitor_name.clone())
                                            .collect::<Vec<_>>();
                                        last_monitor_geometries.resize(names.len(), None);
                                        applied_taskbar_visibility.resize(names.len(), None);
                                        let updates = taskbar_geometry_updates(
                                            &monitors,
                                            &names,
                                            &mut last_monitor_geometries,
                                            taskbar_bounds_mode,
                                            refresh_settings.borrow().taskbar.rows,
                                            edge,
                                        );
                                        let pending = std::mem::take(&mut monitor_update_pending);
                                        // Recheck suppressed windows in case Windows showed one again.
                                        let visibility_check = applied_taskbar_visibility.iter().flatten()
                                            .any(|(attached, fullscreen)| !attached || fullscreen.is_some());
                                        if pending || layout_changed || visibility_check
                                            || updates.iter().flatten().any(|monitor| monitor.placement.is_some())
                                        {
                                            updates
                                        } else {
                                            Vec::new()
                                        }
                                    }
                                    Err(error) => {
                                        next_monitor_refresh = now + TASKBAR_MONITOR_RETRY_INTERVAL;
                                        report_error("taskbar:monitor-refresh", error);
                                        Vec::new()
                                    }
                                }
                            } else {
                                Vec::new()
                            };
                            let (notification_result, notification_host) = {
                                let notification_due = now >= next_notification_refresh;
                                if notification_due {
                                    next_notification_refresh = now + notification_interval;
                                }
                                let mut client = refresh_notification_client.borrow_mut();
                                let known_generation = notification_presentation
                                    .known_generation(client.connection_generation());
                                let result = client.poll_snapshot(
                                    notification_due,
                                    known_generation,
                                );
                                (result, client.connection_generation())
                            };
                            let now = Instant::now();
                            let attention_changed = {
                                let mut attention = refresh_attention.borrow_mut();
                                let mut changed = false;
                                for event in ControlledShellCapability::drain_shell_hook_events() {
                                    changed |= attention.apply(event, now);
                                }
                                attention.tick(now) || changed
                            };
                            let attention_windows = refresh_attention.borrow().active_windows();
                            let settings = refresh_settings.borrow();
                            let taskbar_settings = &settings.taskbar;
                            let taskbar_settings_changed =
                                presented_settings.as_ref() != Some(taskbar_settings);
                            let reduce_motion = settings.accessibility.reduce_motion || force_reduce_motion;
                            let local_windows = taskbar_settings.all_monitors
                                && taskbar_settings.windows_on_current_monitor;
                            if layout_changed && local_windows {
                                task_windows.invalidate(now);
                            }
                            let routing_changed = if layout_changed || local_windows != use_monitor_routing {
                                use_monitor_routing = local_windows;
                                let next = TaskbarWindowRouting::new(&task_monitors, local_windows);
                                let changed = next != routing;
                                routing = next;
                                task_windows.set_monitor_tracking(routing.is_some(), now);
                                changed
                            } else {
                                false
                            };
                            let window_change = match task_windows.refresh(now) {
                                Ok(changed) => changed,
                                Err(error) => {
                                    report_error("taskbar:window-reconcile", error);
                                    false
                                }
                            };
                            let fullscreen_monitor = task_windows.fullscreen_monitor();
                            let inputs = (
                                &taskbar_settings.pins,
                                taskbar_settings.combine_groups,
                                refresh_task_icon_edge.get(),
                                &attention_windows,
                            );
                            let previous_inputs = task_inputs
                                .as_ref()
                                .map(|(pins, combine, edge, attention)| (pins, *combine, *edge, attention));
                            let mut icons = refresh_task_icons.borrow_mut();
                            let icons_in_flight = icons.in_flight.is_some();
                            let icons_changed = icons.collect();
                            let tasks_changed = window_change || routing_changed
                                || previous_inputs != Some(inputs) || icons_changed;
                            if tasks_changed {
                                tasks = visible_tasks(
                                    task_windows.windows(),
                                    inputs.0,
                                    inputs.1,
                                    inputs.2,
                                    &mut icons,
                                    inputs.3,
                                    owns_session.then_some(&refresh_minimized_window_shelf),
                                    routing.as_ref(),
                                    |hwnd| task_windows.monitor_name(hwnd).map(str::to_owned),
                                );
                                task_inputs =
                                    Some((inputs.0.clone(), inputs.1, inputs.2, inputs.3.clone()));
                            }
                            if icons_changed {
                                trace_action("taskbar:icons-ready");
                            }
                            if appearance_changed {
                                icons.theme_changed();
                            }
                            if tasks_changed
                                || appearance_changed
                                || (icons_in_flight && icons.in_flight.is_none())
                            {
                                icons.request_missing(&refresh_background, &taskbar_wake);
                            }
                            drop(icons);
                            let (_, status_result, taskbar_result) =
                                refresh_provider_batch.lock().map_or(
                                    (None, None, None),
                                    |mut batch| {
                                        (
                                            batch.notification.take(),
                                            batch.status.take(),
                                            batch.taskbar.take(),
                                        )
                                    },
                                );
                            if let Some(result) = notification_result {
                                let snapshot = match result {
                                    Ok(NotificationHostResponse::Snapshot(snapshot)) => Some(snapshot),
                                    Ok(_) => None,
                                    Err(reason) => {
                                        trace_action(&format!("notification:provider-error:{reason}"));
                                        None
                                    }
                                };
                                if let Some(mut update) = notification_presentation.reconcile(
                                    &mut refresh_notification_snapshot.borrow_mut(),
                                    notification_host,
                                    snapshot,
                                ) {
                                    if matches!(
                                        pending_notification,
                                        Some(NotificationRefresh::Unavailable | NotificationRefresh::Snapshot { replace_host: true, .. })
                                    ) && let NotificationRefresh::Snapshot { replace_host, .. } = &mut update {
                                        *replace_host = true;
                                    }
                                    pending_notification = Some(update);
                                }
                            }
                            let status_changed = if let Some(result) = status_result {
                                match result {
                                    Ok(response @ SystemStatusHostResponse::Snapshot(_)) => {
                                        let mut reconciler = refresh_status_reconciler.borrow_mut();
                                        let was_empty = reconciler.snapshot().is_none();
                                        if reconciler.apply(response) && was_empty {
                                            trace_action("status:provider-snapshot-ready");
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(_) => {
                                        let mut reconciler = refresh_status_reconciler.borrow_mut();
                                        if reconciler.provider_unavailable() {
                                            trace_action("status:provider-snapshot-lost");
                                        }
                                        if !reconciler.restart_allowed() {
                                            trace_action("status:restart-capacity-exhausted");
                                        }
                                    }
                                }
                                !same_taskbar_status(
                                    presented_system_status.as_ref(),
                                    refresh_status_reconciler.borrow().snapshot(),
                                )
                            } else {
                                false
                            };
                            let taskbar_changed = taskbar_result.is_some_and(|result| {
                                let mut reconciler = refresh_taskbar_state_reconciler.borrow_mut();
                                match result {
                                    Ok(update) => reconciler.apply(update),
                                    Err(_) => reconciler.provider_unavailable(),
                                }
                            });
                            let clock_changed = clock.refresh(
                                Instant::now(),
                                display_events.resumed || display_events.clock_changed,
                                local_date_time_with_next_second,
                            );
                            if trace_presentations && (display_events.resumed || display_events.clock_changed) {
                                trace_action("clock:resampled");
                            }
                            let flyout_due = now >= next_flyout_refresh
                                && refresh_taskbars.borrow().iter()
                                    .any(|surface| surface.system_flyout.borrow().is_some());
                            if !presentation_pending
                                && !active_animations
                                && (!attention_changed || reduce_motion)
                                && !appearance_changed
                                && shell_hotkey_action.is_none()
                                && pending_notification.is_none()
                                && !status_changed
                                && !taskbar_changed
                                && !clock_changed
                                && !flyout_due
                                && !tasks_changed
                                && refreshed_geometries.is_empty()
                                && !taskbar_settings_changed
                                && presented_fullscreen == fullscreen_monitor
                                && presented_reduce_motion == Some(reduce_motion)
                            {
                                continue;
                            }
                            let taskbar_settings = match presented_settings.as_ref() {
                                Some(presented) if !taskbar_settings_changed => {
                                    Cow::Borrowed(presented)
                                }
                                _ => {
                                    if trace_presentations {
                                        trace_action("taskbar:settings-snapshot-copied");
                                    }
                                    Cow::Owned(taskbar_settings.clone())
                                }
                            };
                            // Work inside the application update can save new settings.
                            drop(settings);
                            presentation_pending = false;
                            active_animations = false;
                            next_flyout_refresh = now + Duration::from_millis(500);
                            let taskbar_states = refresh_taskbar_state_reconciler
                                .borrow()
                                .windows()
                                .clone();
                            let application_badges = refresh_taskbar_state_reconciler
                                .borrow()
                                .badges()
                                .to_vec();
                            window_applications.retain_tasks(&tasks);
                            let current_system_snapshot =
                                refresh_status_reconciler.borrow().snapshot().cloned();
                            let current_status = status_at(current_system_snapshot.as_ref(), clock.local);
                            if trace_presentations {
                                trace_action("taskbar:presentation");
                            }
                            if let Err(error) = refresh_app.try_update(|app| {
                                let taskbars = refresh_taskbars.borrow();
                                if appearance_changed {
                                    let appearance = taskbar_ui::desktop_appearance(app.window_appearance());
                                    trace_action(&format!("theme:{}", appearance.as_str()));
                                    app.refresh_windows();
                                }
                                if let Some(action) = shell_hotkey_action {
                                    match action {
                                        ShellHotkeyAction::OpenExplorer => {}
                                        ShellHotkeyAction::ShowDesktop => {
                                            if let Some(session) =
                                                taskbars.iter().find(|surface| surface.is_attached())
                                                    .map(|surface| &surface.show_desktop)
                                            {
                                                run_show_desktop_cycle(
                                                    session,
                                                    &refresh_minimized_window_shelf,
                                                );
                                                trace_action("shell-hotkey:show-desktop");
                                            }
                                        }
                                        ShellHotkeyAction::CycleInput
                                        | ShellHotkeyAction::CycleInputPrevious => {
                                            if let Some(profile_id) = current_system_snapshot
                                                .as_ref()
                                                .and_then(|snapshot| {
                                                    adjacent_input_profile_id(
                                                        snapshot,
                                                        if action
                                                            == ShellHotkeyAction::CycleInput
                                                        {
                                                            1
                                                        } else {
                                                            -1
                                                        },
                                                    )
                                                })
                                            {
                                                apply_system_status_action(
                                                    SystemStatusAction::ActivateInputProfile(
                                                        profile_id,
                                                    ),
                                                    app,
                                                    &refresh_status_commands,
                                                    &refresh_hotkey_start_window,
                                                );
                                                trace_action("shell-hotkey:cycle-input");
                                            } else {
                                                report_error(
                                                    "shell-hotkey:cycle-input",
                                                    "no alternate input profile is available",
                                                );
                                            }
                                        }
                                        ShellHotkeyAction::OpenSearch | ShellHotkeyAction::ToggleStart => {
                                            let (invocation, trace) =
                                                if action == ShellHotkeyAction::OpenSearch {
                                                    (LauncherInvocation::FocusSearch, "shell-hotkey:search")
                                                } else {
                                                    (LauncherInvocation::ToggleStart, "shell-hotkey:start-toggle")
                                                };
                                            let primary = primary_taskbar_monitor(&task_monitors)
                                                .map(|monitor| monitor.device_name.as_str());
                                            if invoke_taskbar_launcher(app, &taskbars, primary, invocation) {
                                                trace_action(trace);
                                            } else {
                                                report_error(
                                                    trace,
                                                    "no live taskbar Start callback is available",
                                                );
                                            }
                                        }
                                        ShellHotkeyAction::OpenScreenSnip => {
                                            trace_action("shell-hotkey:screen-snip-requested");
                                            if let Err(error) = std::thread::Builder::new()
                                                .name("superdesktop-screen-snip".into())
                                                .spawn(|| {
                                                    match platform_win::common::shell_hotkey::open_screen_snipping_overlay() {
                                                        Ok(platform_win::common::shell_hotkey::ScreenSnipCompletion::Captured) => {
                                                            trace_action("shell-hotkey:screen-snip-accepted");
                                                            trace_action("shell-hotkey:screen-snip-captured");
                                                        }
                                                        Ok(platform_win::common::shell_hotkey::ScreenSnipCompletion::Cancelled) => {
                                                            trace_action("shell-hotkey:screen-snip-accepted");
                                                            trace_action("shell-hotkey:screen-snip-cancelled");
                                                        }
                                                        Err(error) => report_error("shell-hotkey:screen-snip", error),
                                                    }
                                                })
                                            {
                                                report_error("shell-hotkey:screen-snip-worker", error);
                                            }
                                        }
                                        ShellHotkeyAction::ActivateTaskbarItem => {
                                            let primary = primary_taskbar_monitor(&task_monitors)
                                                .map(|monitor| monitor.device_name.as_str());
                                            let item = refresh_shell_hotkeys
                                                .as_ref()
                                                .as_ref()
                                                .map_or(0, |hotkeys| hotkeys.taskbar_item());
                                            if invoke_taskbar_item(app, &taskbars, primary, &tasks, item) {
                                                trace_action("shell-hotkey:taskbar-item");
                                            }
                                        }
                                        ShellHotkeyAction::OpenTaskView => {
                                            let primary = primary_taskbar_monitor(&task_monitors)
                                                .map(|monitor| monitor.device_name.as_str());
                                            if invoke_taskbar_task_view(app, &taskbars, primary) {
                                                trace_action("shell-hotkey:task-view");
                                            }
                                        }
                                        ShellHotkeyAction::OpenNetworkPower
                                        | ShellHotkeyAction::OpenNotifications => {
                                            let primary = primary_taskbar_monitor(&task_monitors)
                                                .map(|monitor| monitor.device_name.as_str());
                                            let kind = if action == ShellHotkeyAction::OpenNetworkPower {
                                                SystemFlyoutKind::NetworkPower
                                            } else {
                                                SystemFlyoutKind::Calendar
                                            };
                                            if invoke_taskbar_system_flyout(app, &taskbars, primary, kind) {
                                                trace_action("shell-hotkey:system-flyout");
                                            }
                                        }
                                        ShellHotkeyAction::AltTabForward
                                        | ShellHotkeyAction::AltTabBackward => {
                                            if let Some(monitor) = primary_taskbar_monitor(&task_monitors) {
                                                open_or_cycle_alt_tab(
                                                    app,
                                                    &refresh_alt_tab_window,
                                                    monitor,
                                                    if action == ShellHotkeyAction::AltTabForward {
                                                        1
                                                    } else {
                                                        -1
                                                    },
                                                );
                                            }
                                        }
                                        ShellHotkeyAction::AltTabCommit
                                        | ShellHotkeyAction::AltTabCancel => {
                                            close_alt_tab(
                                                app,
                                                &refresh_alt_tab_window,
                                                action == ShellHotkeyAction::AltTabCommit,
                                            );
                                        }
                                    }
                                }
                                #[cfg(not(target_os = "linux"))]
                                {
                                    // A pop-up that never got the focus is not told when the
                                    // user moves on, so watch which program is in front.
                                    let foreground =
                                        platform_win::common::taskbar::foreground_window_of_another_program();
                                    if foreground != last_foreign_foreground {
                                        last_foreign_foreground = foreground;
                                        if foreground.is_some() {
                                            for surface in taskbars.iter() {
                                                (surface.dismiss_popups)(app);
                                            }
                                        }
                                    }
                                }
                                let mut alive = false;
                                let reregister_appbars = std::mem::take(&mut reregister_appbars);
                                if reregister_appbars {
                                    for surface in taskbars.iter() {
                                        if let Err(error) = surface.restore_appbar(
                                            app,
                                            &mut refresh_taskbar_leases.borrow_mut(),
                                            &taskbar_settings,
                                        ) {
                                            report_error("taskbar:appbar-reregister", error);
                                        }
                                    }
                                }
                                for (index, surface) in taskbars.iter().enumerate() {
                                    let monitor_update = refreshed_geometries.get(index);
                                    if let Some(update) = monitor_update
                                        && let Err(error) = surface.update_monitor(
                                            app,
                                            update.as_ref(),
                                            &mut last_monitor_geometries[index],
                                            &mut refresh_taskbar_leases.borrow_mut(),
                                            &taskbar_settings,
                                        )
                                    {
                                        monitor_update_pending = true;
                                        next_monitor_refresh = next_monitor_refresh
                                            .min(now + TASKBAR_MONITOR_RETRY_INTERVAL);
                                        report_error("taskbar:monitor-geometry", error);
                                    }
                                    let surface_tasks = tasks.for_monitor(&surface.monitor_name);
                                    surface.reconcile_task_preview(app, surface_tasks);
                                    if surface.handle
                                        .update(app, |view, window, cx| {
                                            alive = true;
                                            if let Some(runtime) = &surface.auto_hide
                                                && let Ok(raw) = hwnd(window)
                                            {
                                                let attached = runtime.monitor.lock()
                                                    .is_ok_and(|monitor| monitor.is_some());
                                                let visibility = (attached, fullscreen_monitor);
                                                let previous = applied_taskbar_visibility[index];
                                                if previous != Some(visibility) || monitor_update.is_some() {
                                                    match reconcile_owned_taskbar_visibility(
                                                        raw, attached, fullscreen_monitor,
                                                    ) {
                                                        Ok(changed) => {
                                                            applied_taskbar_visibility[index] = Some(visibility);
                                                            if !attached && previous.is_none_or(|(was_attached, _)| was_attached) {
                                                                trace_action("taskbar:monitor-detached");
                                                            } else if attached && previous.is_some_and(|(was_attached, _)| !was_attached) {
                                                                trace_action("taskbar:monitor-reattached");
                                                            } else if let Some(hidden) = changed {
                                                                trace_action(if hidden {
                                                                    "taskbar:fullscreen-hidden"
                                                                } else {
                                                                    "taskbar:fullscreen-restored"
                                                                });
                                                            }
                                                        }
                                                        Err(error) => {
                                                            presentation_pending = true;
                                                            report_error("taskbar:display-visibility", error);
                                                        }
                                                    }
                                                }
                                            }
                                            let mut settings_changed = false;
                                            if view.reduce_motion != reduce_motion {
                                                view.reduce_motion = reduce_motion;
                                                settings_changed = true;
                                            }
                                            let mut row_geometry_ready =
                                                view.layout.rows.get() == taskbar_settings.rows;
                                            if view.show_labels != taskbar_settings.show_labels {
                                                view.show_labels = taskbar_settings.show_labels;
                                                settings_changed = true;
                                            }
                                            if view.search_mode != taskbar_settings.search_mode {
                                                view.search_mode = taskbar_settings.search_mode;
                                                settings_changed = true;
                                            }
                                            if view.show_task_view != taskbar_settings.show_task_view {
                                                view.show_task_view = taskbar_settings.show_task_view;
                                                settings_changed = true;
                                            }
                                            if view.alignment != taskbar_settings.alignment {
                                                view.alignment = taskbar_settings.alignment;
                                                settings_changed = true;
                                            }
                                            if view.tweaks != taskbar_settings.tweaks {
                                                view.tweaks = taskbar_settings.tweaks;
                                                settings_changed = true;
                                            }
                                            if view.locked != taskbar_settings.locked {
                                                view.locked = taskbar_settings.locked;
                                                if let Ok(raw) = hwnd(window) {
                                                    trace_action(
                                                        if set_owned_taskbar_dock(
                                                            raw,
                                                            !taskbar_settings.locked,
                                                            surface.auto_hide.as_ref().map_or(edge, |runtime| {
                                                                TaskbarEdge::from_top(runtime.top_edge.load(Ordering::Acquire))
                                                            }),
                                                        )
                                                        .is_ok()
                                                        {
                                                            "taskbar:lock-style-synced"
                                                        } else {
                                                            "taskbar:lock-style-rejected"
                                                        },
                                                    );
                                                }
                                                if let Some(resize_rows) = view
                                                    .callbacks
                                                    .as_ref()
                                                    .map(|callbacks| {
                                                        Rc::clone(&callbacks.resize_rows)
                                                    })
                                                {
                                                    resize_rows(
                                                        taskbar_settings.rows,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                settings_changed = true;
                                            }
                                            if view.layout.rows.get() != taskbar_settings.rows {
                                                if let Some(resize_rows) = view
                                                    .callbacks
                                                    .as_ref()
                                                    .map(|callbacks| {
                                                        Rc::clone(&callbacks.resize_rows)
                                                    })
                                                {
                                                    row_geometry_ready = resize_rows(
                                                        taskbar_settings.rows,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                presentation_pending |= !row_geometry_ready;
                                                settings_changed |= row_geometry_ready;
                                            }
                                            if settings_changed || view.tasks.as_slice() != surface_tasks {
                                                let running = surface_tasks
                                                    .iter()
                                                    .map(|task| task.stable_id.clone())
                                                    .collect::<Vec<_>>();
                                                view.layout = TaskbarLayout::calculate(
                                                    if row_geometry_ready {
                                                        taskbar_settings.rows
                                                    } else {
                                                        view.layout.rows.get()
                                                    },
                                                    (window.scale_factor() * 96.0).round() as u32,
                                                    window.bounds().size.width.as_f32()
                                                        * window.scale_factor(),
                                                    &running,
                                                    &taskbar_settings.pins,
                                                );
                                            }
                                            if view.status != current_status {
                                                view.status = current_status.clone();
                                                trace_action("clock:updated");
                                                cx.notify();
                                            }
                                            if view.system_snapshot != current_system_snapshot {
                                                let changed = !same_taskbar_status(
                                                    view.system_snapshot.as_ref(),
                                                    current_system_snapshot.as_ref(),
                                                );
                                                view.system_snapshot = current_system_snapshot.clone();
                                                if changed {
                                                    trace_action("status:snapshot-updated");
                                                    cx.notify();
                                                }
                                            }
                                            let badge_accent = if application_badges.is_empty() {
                                                None
                                            } else {
                                                match taskbar_ui::desktop_appearance(window.appearance()).as_str() {
                                                    "high-contrast" => None,
                                                    theme => platform_win::common::taskbar_badge::accent_fill(theme == "dark"),
                                                }
                                            };
                                            let mut task_visual_changed = false;
                                            for task in surface_tasks {
                                                let overlay = view
                                                    .overlays
                                                    .entry(task.stable_id.clone())
                                                    .or_default();
                                                let (phase_on, steady) = refresh_attention
                                                    .borrow()
                                                    .visual_for(&task.stable_id);
                                                let before = (
                                                    overlay.attention,
                                                    overlay.attention_phase_on,
                                                    overlay.attention_steady,
                                                    overlay.progress,
                                                    overlay.animation_phase,
                                                );
                                                overlay.attention = task.attention;
                                                overlay.attention_phase_on = phase_on;
                                                overlay.attention_steady = steady;
                                                overlay.progress =
                                                    progress_for_task(&task.stable_id, &taskbar_states);
                                                let badge = badge_for_task(
                                                    &task.stable_id,
                                                    &taskbar_states,
                                                    &application_badges,
                                                    &mut window_applications,
                                                );
                                                let badge_fill = matches!(
                                                    badge,
                                                    Some(TaskBadge::Count(_) | TaskBadge::Symbol(_))
                                                )
                                                .then_some(badge_accent)
                                                .flatten();
                                                if overlay.badge != badge || overlay.badge_fill != badge_fill {
                                                    overlay.badge = badge;
                                                    overlay.badge_fill = badge_fill;
                                                    task_visual_changed = true;
                                                    trace_action("taskbar:badge-updated");
                                                }
                                                if !reduce_motion && overlay.progress == ProgressState::Indeterminate {
                                                    active_animations = true;
                                                    overlay.animation_phase =
                                                        (overlay.animation_phase + 80) % 1_001;
                                                } else {
                                                    overlay.animation_phase = 0;
                                                }
                                                task_visual_changed |= before
                                                    != (
                                                        task.attention,
                                                        phase_on,
                                                        steady,
                                                        overlay.progress,
                                                        overlay.animation_phase,
                                                    );
                                                if trace_presentations {
                                                    if before.1 != phase_on {
                                                        trace_action(if phase_on {
                                                            "taskbar:attention-on"
                                                        } else {
                                                            "taskbar:attention-off"
                                                        });
                                                    }
                                                    if !before.2 && steady {
                                                        trace_action("taskbar:attention-steady");
                                                    }
                                                }
                                            }
                                            if view.tasks.as_slice() != surface_tasks {
                                                view.tasks = surface_tasks.to_vec();
                                                let live = surface_tasks
                                                    .iter()
                                                    .map(|task| task.stable_id.as_str())
                                                    .collect::<std::collections::BTreeSet<_>>();
                                                view.overlays
                                                    .retain(|stable_id, _| live.contains(stable_id.as_str()));
                                                trace_action("shell-event");
                                                if trace_presentations {
                                                    trace_action(&format!("taskbar:presented-tasks:{}", surface_tasks.len()));
                                                }
                                                cx.notify();
                                            } else if task_visual_changed || settings_changed {
                                                cx.notify();
                                            }
                                            // A taskbar can open after the only snapshot arrived, and the
                                            // host then reports no further change.
                                            if pending_notification.is_none()
                                                && !view.notification_area.provider_available()
                                                && let Some(snapshot) = refresh_notification_snapshot.borrow().as_ref()
                                                && view.notification_area.apply_snapshot(snapshot.clone(), 5)
                                            {
                                                trace_action("notification:snapshot-restored");
                                                cx.notify();
                                            }
                                            if let Some(update) = &pending_notification {
                                                let changed = match update {
                                                    NotificationRefresh::Snapshot { snapshot, replace_host } => {
                                                        if *replace_host {
                                                            view.notification_area.provider_unavailable();
                                                            trace_action("notification:host-reconnected");
                                                        }
                                                        view.notification_area.apply_snapshot(snapshot.clone(), 5)
                                                    }
                                                    NotificationRefresh::Unavailable => {
                                                        let available = view.notification_area.provider_available();
                                                        if available {
                                                            view.notification_area.provider_unavailable();
                                                            trace_action("notification:snapshot-lost");
                                                        }
                                                        available
                                                    }
                                                };
                                                if changed {
                                                    trace_action(
                                                        "notification:snapshot-reconciled",
                                                    );
                                                    cx.notify();
                                                }
                                            }
                                        })
                                        .is_err()
                                    {
                                        continue;
                                    }
                                }
                                for surface in taskbars.iter() {
                                    let slot = &surface.system_flyout;
                                    let handle = slot
                                        .borrow()
                                        .as_ref()
                                        .map(|(_, handle)| *handle);
                                    if let Some(handle) = handle {
                                        let updated = handle.update(app, |view, window, cx| {
                                            let current_notifications =
                                                refresh_notification_snapshot.borrow().clone();
                                            let updated_theme = appearance_changed && view.update_theme(
                                                system_flyout_presentation(live_desktop_catalog(), window.appearance()).theme,
                                            );
                                            let updated_status = view.reconcile(
                                                current_system_snapshot.clone(),
                                                current_status.clone(),
                                                current_notifications,
                                            );
                                            if updated_theme || updated_status {
                                                cx.notify();
                                            }
                                        });
                                        if updated.is_err() {
                                            slot.borrow_mut().take();
                                        }
                                    }
                                }
                                if !alive {
                                    app.quit();
                                }
                            }) {
                                presentation_pending = true;
                                report_error("taskbar:refresh-update", error);
                            } else {
                                if let Cow::Owned(taskbar_settings) = taskbar_settings {
                                    presented_settings = Some(taskbar_settings);
                                }
                                presented_fullscreen = fullscreen_monitor;
                                presented_reduce_motion = Some(reduce_motion);
                                presented_system_status = current_system_snapshot;
                                pending_notification = None;
                            }
                        }
                    })
                    .detach();
            }

            if let Some(duration) = duration {
                let background = cx.background_executor().clone();
                let foreground = cx.foreground_executor().clone();
                let async_app = cx.to_async();
                let terminal_for_timer = Rc::clone(&terminal_for_app);
                let leases_for_timer = Rc::clone(&leases);
                let context_for_timer = Rc::clone(&taskbar_context_window);
                let settings_for_timer = Rc::clone(&taskbar_settings_window);
                let taskbars_for_timer = Rc::clone(&live_taskbars);
                let auto_hide_config_for_timer = Rc::clone(&persisted_settings);
                let status_commands_for_timer = status_commands.clone();
                let provider_worker_for_timer = Rc::clone(&provider_refresh_worker);
                foreground
                    .spawn(async move {
                        background.timer(duration).await;
                        let mut retry_count = 0_u8;
                        loop {
                            match async_app.try_update(|app| {
                            status_commands_for_timer.stop();
                            if let Some(worker) = provider_worker_for_timer.borrow_mut().take() {
                                let _ = worker.join();
                            }
                            let rows = auto_hide_config_for_timer.borrow().taskbar.rows;
                            let taskbars = taskbars_for_timer.borrow();
                            for surface in taskbars.iter() {
                                let Some(runtime) = &surface.auto_hide else {
                                    continue;
                                };
                                stop_taskbar_reveal_worker(
                                    &runtime.stop_reveal_worker,
                                    &runtime.reveal_worker,
                                );
                                let Some(monitor) = runtime.current_monitor() else {
                                    continue;
                                };
                                let edge = TaskbarEdge::from_top(runtime.top_edge.load(Ordering::Acquire));
                                let geometry = taskbar_physical_geometry_at(&monitor, shell, rows, edge);
                                let _ = surface.handle.update(app, |_, window, _| {
                                    if let Ok(raw) = hwnd(window)
                                        && move_owned_taskbar_client(
                                            raw,
                                            geometry.left,
                                            geometry.top,
                                            geometry.width,
                                            geometry.height,
                                        )
                                        .is_ok()
                                    {
                                        trace_action("taskbar:auto-hide-teardown-visible");
                                    }
                                });
                                *runtime.state.borrow_mut() = AutoHideState::Visible;
                            }
                            for lease in leases_for_timer.borrow_mut().iter_mut() {
                                lease.teardown();
                            }
                            for handle in &desktop_handles {
                                let _ = handle.update(app, |_, window, _| window.remove_window());
                            }
                            for surface in taskbars.iter() {
                                let _ = surface.handle.update(app, |_, window, _| window.remove_window());
                                if let Some((_, handle)) = surface.system_flyout.borrow_mut().take() {
                                    let _ = handle.update(app, |_, window, _| window.remove_window());
                                }
                            }
                            if let Some(handle) = context_for_timer.borrow_mut().take() {
                                let _ = handle.update(app, |_, window, _| window.remove_window());
                            }
                            if let Some(handle) = settings_for_timer.borrow_mut().take() {
                                let _ = handle.update(app, |_, window, _| window.remove_window());
                            }
                            *terminal_for_timer.borrow_mut() = Some(Ok(()));
                            app.quit();
                            }) {
                                Ok(()) => break,
                                Err(error) if retry_count < 20 => {
                                    retry_count = retry_count.saturating_add(1);
                                    report_error("shutdown:async-update-retry", error);
                                    background.timer(Duration::from_millis(10)).await;
                                }
                                Err(error) => {
                                    report_error("shutdown:async-update-rejected", error);
                                    break;
                                }
                            }
                        }
                    })
                    .detach();
            }
        });
    if let Some(native_taskbar) = native_taskbar {
        // The tray host must be gone before applications register with Explorer.
        notification_client_at_exit.borrow_mut().shutdown();
        native_taskbar.release();
        trace_action("taskbar:windows-taskbar-released");
    }
    terminal.borrow_mut().take().unwrap_or(Ok(()))
}

#[cfg(test)]
mod badge_tests {
    use super::*;
    use shell_provider_protocol::{
        IconData, TaskbarAttentionState, TaskbarBadgeGlyph, TaskbarOverlayIcon,
        TaskbarProgressState, TaskbarWindowIdentity,
    };

    fn state(hwnd: isize, sequence: u64) -> ((isize, u32), TaskbarWindowState) {
        (
            (hwnd, 4),
            TaskbarWindowState {
                identity: TaskbarWindowIdentity {
                    process_id: 4,
                    session_id: 1,
                    hwnd_identity: hwnd as i64,
                    observation_generation: 1,
                },
                progress: TaskbarProgressState::none(),
                attention: TaskbarAttentionState::none(),
                overlay: Some(TaskbarOverlayIcon {
                    images: vec![IconData {
                        width: 1,
                        height: 1,
                        rgba: vec![1, 2, 3, 4],
                    }],
                    description: format!("overlay {sequence}"),
                    sequence,
                }),
            },
        )
    }

    fn description(badge: Option<TaskBadge>) -> Option<String> {
        match badge? {
            TaskBadge::Icon { description, .. } => Some(description),
            _ => None,
        }
    }

    #[test]
    fn combined_button_shows_the_overlay_that_was_set_last() {
        let mut states = BTreeMap::from([state(0x10, 5), state(0x20, 9), state(0x30, 12)]);
        let mut applications = WindowApplications::default();
        let mut shown = |states: &_, id| description(badge_for_task(id, states, &[], &mut applications));
        assert_eq!(shown(&states, "task-group:10,20").as_deref(), Some("overlay 9"));
        states.remove(&(0x20, 4));
        assert_eq!(shown(&states, "task-group:10,20").as_deref(), Some("overlay 5"));
        assert_eq!(shown(&states, "task-group:40,50"), None);
    }

    #[test]
    fn packaged_badge_matches_the_window_application_and_yields_to_an_overlay() {
        let badges = [
            TaskbarApplicationBadge {
                application_id: "Mail_x!App".into(),
                value: TaskbarBadgeValue::Number(3),
            },
            TaskbarApplicationBadge {
                application_id: "Chat_x!App".into(),
                value: TaskbarBadgeValue::Glyph(TaskbarBadgeGlyph::NewMessage),
            },
        ];
        let mut applications = WindowApplications(BTreeMap::from([
            (0x10, "mail_x!app".to_owned()),
            (0x20, "Chat_x!App".to_owned()),
            (0x30, "Other_x!App".to_owned()),
        ]));
        let mut shown = |states: &_, id| badge_for_task(id, states, &badges, &mut applications);
        let none = BTreeMap::new();
        assert_eq!(shown(&none, "task-group:10,30"), Some(TaskBadge::Count(3)));
        assert_eq!(
            shown(&none, "task-group:20,30"),
            Some(TaskBadge::Symbol(TaskbarBadgeGlyph::NewMessage))
        );
        assert_eq!(shown(&none, "task-group:30,30"), None);
        let states = BTreeMap::from([state(0x10, 1)]);
        assert_eq!(description(shown(&states, "task-group:10,30")).as_deref(), Some("overlay 1"));
    }
}

#[cfg(test)]
mod live_parity_tests {
    use super::{
        AttentionRuntime, DEFAULT_FLASH_EDGES, HSHELL_FLASH, HSHELL_WINDOWACTIVATED,
        ICON_CACHE_LIMIT, MonitorRecord, SystemStatusCommandFailure, apply_taskbar_context_setting,
        execute_system_status_command, normalized_start_window_size, prune_icon_cache,
        reconcile_desktop_item_positions, start_window_geometry, start_window_geometry_with_size,
        start_options, start_window_size_limits, options_at_taskbar_edge, taskbar_physical_geometry_at,
        TaskbarPhysicalGeometry, TaskbarEdge,
    };
    use crate::status_client::StatusReconciler;
    use desktop_ui::AccessibleNode;
    use gpui::{WindowBounds, point, px};
    use platform_win::common::appbar_shell_hook::OwnedShellHookEvent;
    use platform_win::common::monitor_dpi_start::ScreenRect;
    use settings_store::{TaskbarAlignment, TaskbarSearchMode, TaskbarSettings};
    use shell_provider_protocol::{
        AudioStatus, ClockCalendarStatus, InputProfile, InputProfileKind, InputStatus,
        NetworkStatus, PowerStatus, StatusAvailability, SystemStatusCommand,
        SystemStatusCommandRequest, SystemStatusCommandTerminal, SystemStatusHostRequest,
        SystemStatusHostResponse, SystemStatusSnapshot, SystemStatusTerminalKind,
    };
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::path::Path;

    fn taskbar_physical_geometry(
        monitor: &MonitorRecord,
        shell: bool,
        rows: u8,
    ) -> TaskbarPhysicalGeometry {
        taskbar_physical_geometry_at(monitor, shell, rows, TaskbarEdge::Bottom)
    }

    #[test]
    fn top_taskbar_and_start_use_the_selected_monitor_edge() {
        let monitor = MonitorRecord {
            device_name: "top-fixture".into(),
            primary: true,
            bounds: ScreenRect { left: 1920, top: -1080, right: 3840, bottom: 0 },
            work_area: ScreenRect { left: 1920, top: -1040, right: 3840, bottom: -40 },
            dpi_x: 120,
            dpi_y: 120,
        };
        let shell = taskbar_physical_geometry_at(&monitor, true, 2, TaskbarEdge::Top);
        let preview = taskbar_physical_geometry_at(&monitor, false, 2, TaskbarEdge::Top);
        assert_eq!(shell.top, -1080);
        assert_eq!(preview.top, -1040);
        assert_eq!(preview.height, 100);
        let options = options_at_taskbar_edge(&monitor, TaskbarEdge::Top, |monitor| {
            start_options(monitor, false, 2, TaskbarAlignment::Left, Some(500), Some(420))
        });
        let Some(WindowBounds::Windowed(bounds)) = options.window_bounds else {
            panic!("expected an anchored start menu");
        };
        assert!(bounds.origin.y >= px((-1040.0 + 100.0) / 1.25));
        assert!(bounds.origin.y + bounds.size.height <= px(-40.0 / 1.25));
    }

    #[test]
    fn taskbar_window_groups_follow_the_window_to_its_new_display() {
        let window = |hwnd| super::OwnedTaskWindow {
            hwnd_identity: hwnd,
            process_id: 2,
            window_identity: format!("win:2:{hwnd:X}"),
            application_identity: "fixture.exe".into(),
            title: format!("Fixture window {hwnd}"),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: hwnd == 2,
            foreground: hwnd == 1,
        };
        let routing = super::TaskbarWindowRouting {
            displays: BTreeSet::from(["primary".into(), "second".into()]),
            primary: "primary".into(),
        };
        let mut icons = super::TaskIconCache::default();
        let mut route = |routing, first| super::visible_tasks(
            vec![window(1), window(2), window(3)],
            &[], true, 32, &mut icons, &BTreeSet::new(), None, routing,
            |hwnd| match hwnd {
                1 => Some(String::from(first)),
                2 => Some("second".into()),
                _ => None,
            },
        );
        let local = route(Some(&routing), "primary");
        assert_eq!(local.for_monitor("primary")[0].stable_id, "task-group:1,3");
        assert_eq!(local.for_monitor("second")[0].stable_id, "win:2:2");
        assert!(local.for_monitor("second")[0].minimized);

        let moved = route(Some(&routing), "second");
        assert_eq!(moved.for_monitor("primary")[0].stable_id, "win:2:3");
        assert_eq!(moved.for_monitor("second")[0].stable_id, "task-group:1,2");
        assert!(moved.for_monitor("second")[0].active);

        let shared = route(None, "second");
        assert_eq!(shared.for_monitor("primary"), shared.for_monitor("second"));
        assert_eq!(shared.for_monitor("primary")[0].group_size, 3);
    }

    #[test]
    fn closed_desktop_pins_keep_their_order_even_on_displays_without_windows() {
        #[cfg(windows)]
        let (closed, running) = (r"C:\Apps\Closed.exe", r"C:\Apps\Running.exe");
        #[cfg(not(windows))]
        let (closed, running) = ("/apps/Closed.desktop", "/apps/Running.desktop");
        let windows = vec![super::OwnedTaskWindow {
            hwnd_identity: 1,
            process_id: 2,
            window_identity: "win:2:1".into(),
            application_identity: running.to_ascii_lowercase(),
            title: "Running".into(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: false,
            foreground: true,
        }];
        let pins = vec![
            closed.into(),
            running.into(),
            closed.to_ascii_lowercase(),
            "relative.exe".into(),
        ];
        let routing = super::TaskbarWindowRouting {
            displays: BTreeSet::from(["primary".into(), "second".into()]),
            primary: "primary".into(),
        };
        let closed_id = format!("task-pin:{closed}");
        let running_pin_id = format!("task-pin:{running}");
        let mut icons = super::TaskIconCache::default();
        let tasks = super::visible_tasks(
            windows,
            &pins,
            true,
            32,
            &mut icons,
            &BTreeSet::new(),
            None,
            Some(&routing),
            |_| Some("primary".into()),
        );
        let primary = tasks.for_monitor("primary");
        assert_eq!(primary.len(), 2);
        assert_eq!(primary[0].stable_id, closed_id);
        assert_eq!(primary[0].group_size, 0);
        assert_eq!(primary[0].launch_target.as_deref(), Some(closed));
        assert!(!primary[0].minimized);
        assert_eq!(primary[1].stable_id, "win:2:1");
        assert_eq!(
            primary[1].launch_target.as_deref(),
            Some(running.to_ascii_lowercase().as_str())
        );
        let second = tasks.for_monitor("second");
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].stable_id, closed_id);
        assert_eq!(second[1].stable_id, running_pin_id);
        assert_eq!(primary[1].pinned_application.as_deref(), Some(running));
        assert_eq!(second[0].pinned_application.as_deref(), Some(closed));
    }

    #[test]
    fn taskbar_drag_places_item_on_the_pointer_side_of_the_target() {
        let mut pins = ["A.exe", "B.exe", "C.exe", "D.exe"].map(str::to_owned);
        assert!(super::place_taskbar_item(&mut pins, "a.EXE", "C.exe", true));
        assert_eq!(pins, ["B.exe", "C.exe", "A.exe", "D.exe"]);
        assert!(super::place_taskbar_item(&mut pins, "D.exe", "b.exe", false));
        assert_eq!(pins, ["D.exe", "B.exe", "C.exe", "A.exe"]);
        // Dragging right stops in front of the target until the pointer crosses its middle.
        assert!(super::place_taskbar_item(&mut pins, "D.exe", "C.exe", false));
        assert_eq!(pins, ["B.exe", "D.exe", "C.exe", "A.exe"]);
        assert!(super::place_taskbar_item(&mut pins, "D.exe", "C.exe", true));
        assert_eq!(pins, ["B.exe", "C.exe", "D.exe", "A.exe"]);
        // Dragging left stops behind the target until the pointer crosses its middle.
        assert!(super::place_taskbar_item(&mut pins, "A.exe", "B.exe", true));
        assert_eq!(pins, ["B.exe", "A.exe", "C.exe", "D.exe"]);
        // The same request again, as a pointer resting on one side sends it, changes nothing.
        assert!(!super::place_taskbar_item(&mut pins, "A.exe", "B.exe", true));
        assert!(!super::place_taskbar_item(&mut pins, "A.exe", "C.exe", false));
        assert!(!super::place_taskbar_item(&mut pins, "B.exe", "missing.exe", true));
        assert!(!super::place_taskbar_item(&mut pins, "missing.exe", "B.exe", true));
        assert!(!super::place_taskbar_item(&mut pins, "B.exe", "b.exe", true));
        assert_eq!(pins, ["B.exe", "A.exe", "C.exe", "D.exe"]);
    }

    #[test]
    fn task_icon_results_cache_misses_and_drop_retired_sources() {
        use super::{TaskIconCache, TaskIconSource};

        let live = TaskIconSource {
            window: Some((10, 2)),
            application: r"C:\Apps\Fixture.exe".into(),
            edge: 32,
        };
        let retired = TaskIconSource { edge: 24, ..live.clone() };
        let missing = TaskIconSource { window: None, ..live.clone() };
        let icon = super::IconData { width: 1, height: 1, rgba: vec![0, 0, 0, 255] };
        let mut icons = TaskIconCache::default();
        assert!(icons.icon(live.clone()).is_none());
        assert!(icons.icon(missing.clone()).is_none());
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        icons.in_flight = Some(receiver);
        assert!(!icons.collect());
        sender.send(vec![
            (live.clone(), Some(icon.clone())),
            (retired.clone(), Some(icon.clone())),
            (missing.clone(), None),
        ]).expect("send batch");
        assert!(icons.collect());
        assert_eq!(icons.icon(live), Some(icon));
        assert_eq!(icons.loaded.get(&missing), Some(&None));
        assert!(!icons.loaded.contains_key(&retired));
    }

    #[test]
    fn task_view_discovers_other_desktops_from_cloaked_windows() {
        use super::{OwnedTaskWindow, VirtualDesktopMembership, task_view_observes_membership};

        let mut window = OwnedTaskWindow {
            hwnd_identity: 1,
            process_id: 2,
            window_identity: "win:2:1".into(),
            application_identity: "fixture.exe".into(),
            title: "Fixture window".into(),
            visible: true,
            tool_window: false,
            cloaked: true,
            owned_transient: false,
            minimized: false,
            foreground: false,
        };
        let mut observed = VirtualDesktopMembership { desktop_id: 7, on_current_desktop: false };
        assert!(task_view_observes_membership(&window, observed));
        observed.on_current_desktop = true;
        assert!(!task_view_observes_membership(&window, observed));
        window.cloaked = false;
        assert!(task_view_observes_membership(&window, observed));
        observed.desktop_id = 0;
        assert!(!task_view_observes_membership(&window, observed));
    }
    use std::time::Instant;
    use taskbar_ui::TaskbarContextCommand;
    use taskbar_ui::WindowsGuiMetrics;

    #[test]
    fn downloads_reveal_supervisor_restarts_an_exited_child_and_closes_its_replacement() {
        use std::{
            io::Read as _,
            process::{Command, Stdio},
            sync::mpsc,
            time::Duration,
        };

        let executable = std::env::current_exe().unwrap();
        let (launched, observed) = mpsc::channel();
        let mut launches = 0;
        let supervisor = super::DownloadsRevealSupervisor::start_worker(
            Duration::from_millis(20),
            move || {
                launches += 1;
                let mut child = Command::new(&executable)
                    .args([
                        "--exact",
                        "surface_runtime::live_parity_tests::downloads_reveal_stdin_fixture",
                        "--ignored",
                        "--nocapture",
                    ])
                    .stdin(if launches == 1 {
                        Stdio::null()
                    } else {
                        Stdio::piped()
                    })
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                launched
                    .send((child.id(), child.stdout.take().unwrap()))
                    .unwrap();
                Some(super::DownloadsRevealResident(child))
            },
        )
        .unwrap();

        let (first, _) = observed.recv_timeout(Duration::from_secs(5)).unwrap();
        let (replacement, mut output) = observed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(first, replacement);
        drop(supervisor);
        let mut response = String::new();
        output.read_to_string(&mut response).unwrap();
        assert!(response.contains("reveal owner pipe closed"), "{response}");
        assert!(observed.try_recv().is_err());
    }

    #[test]
    #[ignore = "child process for the Downloads reveal supervisor test"]
    fn downloads_reveal_stdin_fixture() {
        std::io::read_to_string(std::io::stdin()).unwrap();
        println!("reveal owner pipe closed");
    }

    #[test]
    fn shell_attention_flashes_then_holds_until_activation() {
        let start = Instant::now();
        let cadence = std::time::Duration::from_millis(u64::from(
            platform_win::common::appbar_shell_hook::system_attention_cadence_ms(),
        ));
        let mut runtime = AttentionRuntime::default();
        let flash = OwnedShellHookEvent {
            code: HSHELL_FLASH,
            hwnd_identity: 0x2a,
            process_id: 1,
            session_id: 1,
        };
        assert!(runtime.apply(flash, start));
        assert_eq!(runtime.visual_for("win:1:2A"), (true, false));
        assert_eq!(runtime.next_edge(), Some(start + cadence));
        assert!(!runtime.tick(start));
        assert!(runtime.tick(start + cadence));
        assert_eq!(runtime.visual_for("win:1:2A"), (false, false));
        assert!(!runtime.apply(flash, start + cadence));
        assert_eq!(runtime.next_edge(), Some(start + cadence * 2));
        let steady = start + cadence * u32::from(DEFAULT_FLASH_EDGES);
        assert!(runtime.tick(steady));
        assert_eq!(runtime.visual_for("win:1:2A"), (true, true));
        assert_eq!(runtime.next_edge(), None);
        assert!(!runtime.apply(flash, steady));
        assert!(!runtime.tick(steady + cadence));
        assert!(runtime.apply(
            OwnedShellHookEvent {
                code: HSHELL_WINDOWACTIVATED,
                hwnd_identity: 0x2a,
                process_id: 1,
                session_id: 1,
            },
            steady,
        ));
        assert_eq!(runtime.visual_for("win:1:2A"), (false, false));
    }

    fn product_start_composition_is_owned(source: &str) -> bool {
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        production.contains("StartView::new")
            && production.contains("start:owned-opened")
            && production.contains("start:closed")
            && !production.contains("invoke_start_host_controlled")
            && !production.contains("SUPERDESKTOP_VERIFICATION_OWNED_START")
            && !production.contains("StartMenuExperienceHost")
            && !production.contains("SearchHost")
            && !production.contains("ShellExperienceHost")
            && !production.contains("explorer.exe")
    }

    fn product_status_has_no_fixed_provider_values(source: &str) -> bool {
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        !production.contains("ProviderState::Available(\"online\"")
            && !production.contains("ProviderState::Available(40)")
            && !production.contains("ProviderState::Available(false)")
            && !production.contains("ProviderState::Available(\"zh-TW\"")
            && production.contains("system-status-host-not-ready")
    }

    #[test]
    fn product_status_source_rejects_fixed_provider_values() {
        assert!(product_status_has_no_fixed_provider_values(include_str!(
            "surface_runtime.rs"
        )));
        let fixed_fixture = r#"
            CoreStatus {
                network: ProviderState::Available("online".into()),
                volume: ProviderState::Available(40),
                muted: ProviderState::Available(false),
                input_language: ProviderState::Available("zh-TW".into()),
            }
        "#;
        assert!(!product_status_has_no_fixed_provider_values(fixed_fixture));
    }

    fn status_snapshot(host_generation: u64, snapshot_generation: u64) -> SystemStatusSnapshot {
        SystemStatusSnapshot {
            host_generation,
            snapshot_generation,
            network: StatusAvailability::Available(NetworkStatus {
                connected: true,
                internet: true,
                display_name: "fixture".into(),
                wifi: StatusAvailability::Unavailable {
                    reason: "fixture".into(),
                },
            }),
            audio: StatusAvailability::Available(AudioStatus {
                endpoint_id: "fixture-audio".into(),
                volume_percent: 40,
                muted: false,
                outputs: Vec::new(),
                inputs: Vec::new(),
            }),
            power: StatusAvailability::Available(PowerStatus {
                ac_online: true,
                charging: false,
                battery_percent: None,
            }),
            clock: StatusAvailability::Available(ClockCalendarStatus {
                unix_ms: 1,
                locale: "en-US".into(),
                time_zone: "UTC".into(),
            }),
            input: StatusAvailability::Available(InputStatus {
                active_profile_id: "input".into(),
                profiles: vec![InputProfile {
                    id: "input".into(),
                    language_tag: "en-US".into(),
                    display_name: "English".into(),
                    input_method_name: "US keyboard".into(),
                    kind: InputProfileKind::LegacyKeyboardLayout,
                    language_id: 0x0409,
                    tsf_class_id: None,
                    tsf_profile_id: None,
                    hkl: None,
                }],
            }),
            overflowed: false,
        }
    }

    fn status_terminal(
        correlation_id: &str,
        host_generation: u64,
        terminal: SystemStatusTerminalKind,
    ) -> SystemStatusHostResponse {
        SystemStatusHostResponse::Terminal(SystemStatusCommandTerminal {
            correlation_id: correlation_id.into(),
            host_generation,
            observed_snapshot_generation: (terminal == SystemStatusTerminalKind::Observed)
                .then_some(2),
            terminal,
            message: String::new(),
        })
    }

    fn run_status_script(
        command: SystemStatusCommand,
        responses: Vec<Result<SystemStatusHostResponse, &'static str>>,
        now_values: Vec<u64>,
    ) -> (
        Result<super::SystemStatusCommandExecution, SystemStatusCommandFailure>,
        Vec<SystemStatusHostRequest>,
        StatusReconciler,
    ) {
        run_status_script_from(1, command, responses, now_values)
    }

    fn run_status_script_from(
        initial_host_generation: u64,
        command: SystemStatusCommand,
        responses: Vec<Result<SystemStatusHostResponse, &'static str>>,
        now_values: Vec<u64>,
    ) -> (
        Result<super::SystemStatusCommandExecution, SystemStatusCommandFailure>,
        Vec<SystemStatusHostRequest>,
        StatusReconciler,
    ) {
        let mut reconciler = StatusReconciler::default();
        assert!(
            reconciler.apply(SystemStatusHostResponse::Snapshot(status_snapshot(
                initial_host_generation,
                1,
            )))
        );
        let mut responses = VecDeque::from(responses);
        let mut requests = Vec::new();
        let mut now_values = VecDeque::from(now_values);
        let result = execute_system_status_command(
            command,
            std::time::Duration::from_millis(1_000),
            &mut reconciler,
            |request, _| {
                requests.push(request.clone());
                responses.pop_front().expect("scripted response")
            },
            || now_values.pop_front().expect("scripted clock"),
        );
        assert!(responses.is_empty(), "unused scripted responses");
        (result, requests, reconciler)
    }

    #[test]
    fn status_command_ordinary_success_and_provider_failure_are_not_retried() {
        for terminal in [
            SystemStatusTerminalKind::Observed,
            SystemStatusTerminalKind::ProviderFailure,
        ] {
            let (result, requests, reconciler) = run_status_script(
                SystemStatusCommand::SetVolume { volume_percent: 44 },
                vec![
                    Ok(status_terminal("host", 1, terminal)),
                    Ok(SystemStatusHostResponse::Snapshot(status_snapshot(1, 3))),
                ],
                vec![100],
            );
            let execution = result.expect("terminal execution");
            assert!(!execution.recovered_stale_generation);
            assert_eq!(requests.len(), 2);
            assert_eq!(reconciler.snapshot().unwrap().snapshot_generation, 3);
        }
    }

    #[test]
    fn command_host_generation_is_used_when_observer_lineage_is_numerically_newer() {
        let (result, requests, reconciler) = run_status_script_from(
            20,
            SystemStatusCommand::SetVolume { volume_percent: 55 },
            vec![
                Ok(status_terminal(
                    "observer-generation-rejected",
                    10,
                    SystemStatusTerminalKind::StaleGeneration,
                )),
                Ok(SystemStatusHostResponse::Snapshot(status_snapshot(10, 4))),
                Ok(status_terminal(
                    "command-host-observed",
                    10,
                    SystemStatusTerminalKind::Observed,
                )),
                Ok(SystemStatusHostResponse::Snapshot(status_snapshot(10, 6))),
            ],
            vec![100, 200],
        );
        assert!(
            result
                .expect("command-host retry")
                .recovered_stale_generation
        );
        let retry = requests
            .iter()
            .filter_map(|request| match request {
                SystemStatusHostRequest::Command { request } => Some(request),
                _ => None,
            })
            .nth(1)
            .expect("retry request");
        assert_eq!(retry.expected_host_generation, 10);
        assert_eq!(reconciler.snapshot().unwrap().host_generation, 20);
    }

    #[test]
    fn volume_and_mute_resynchronize_once_then_complete_with_fresh_identity() {
        for command in [
            SystemStatusCommand::SetVolume { volume_percent: 52 },
            SystemStatusCommand::SetMute { muted: true },
        ] {
            let (result, requests, reconciler) = run_status_script(
                command.clone(),
                vec![
                    Ok(status_terminal(
                        "stale",
                        2,
                        SystemStatusTerminalKind::StaleGeneration,
                    )),
                    Ok(SystemStatusHostResponse::Snapshot(status_snapshot(2, 1))),
                    Ok(status_terminal(
                        "observed",
                        2,
                        SystemStatusTerminalKind::Observed,
                    )),
                    Ok(SystemStatusHostResponse::Snapshot(status_snapshot(2, 3))),
                ],
                vec![1_000, 2_000],
            );
            let execution = result.expect("recovered execution");
            assert!(execution.recovered_stale_generation);
            assert_eq!(requests.len(), 4);
            let commands = requests
                .iter()
                .filter_map(|request| match request {
                    SystemStatusHostRequest::Command { request } => Some(request),
                    _ => None,
                })
                .collect::<Vec<&SystemStatusCommandRequest>>();
            assert_eq!(commands.len(), 2);
            assert_eq!(commands[0].expected_host_generation, 1);
            assert_eq!(commands[1].expected_host_generation, 2);
            assert_ne!(commands[0].correlation_id, commands[1].correlation_id);
            assert_eq!(commands[0].deadline_unix_ms, 2_000);
            assert_eq!(commands[1].deadline_unix_ms, 3_000);
            assert_eq!(commands[0].command, command);
            assert_eq!(commands[1].command, command);
            assert_eq!(reconciler.snapshot().unwrap().host_generation, 2);
            assert_eq!(reconciler.snapshot().unwrap().snapshot_generation, 3);
        }
    }

    #[test]
    fn second_stale_terminal_stops_at_two_attempts() {
        let (result, requests, _) = run_status_script(
            SystemStatusCommand::SetVolume { volume_percent: 60 },
            vec![
                Ok(status_terminal(
                    "stale-one",
                    2,
                    SystemStatusTerminalKind::StaleGeneration,
                )),
                Ok(SystemStatusHostResponse::Snapshot(status_snapshot(2, 1))),
                Ok(status_terminal(
                    "stale-two",
                    3,
                    SystemStatusTerminalKind::StaleGeneration,
                )),
                Ok(SystemStatusHostResponse::Snapshot(status_snapshot(3, 1))),
            ],
            vec![10, 20],
        );
        let execution = result.expect("bounded final terminal");
        let SystemStatusHostResponse::Terminal(terminal) = execution.response else {
            panic!("terminal response")
        };
        assert_eq!(terminal.terminal, SystemStatusTerminalKind::StaleGeneration);
        assert_eq!(requests.len(), 4);
        assert_eq!(
            requests
                .iter()
                .filter(|request| matches!(request, SystemStatusHostRequest::Command { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn invalid_command_response_and_failed_resync_never_replay() {
        let (invalid, requests, _) = run_status_script(
            SystemStatusCommand::SetMute { muted: true },
            vec![Ok(SystemStatusHostResponse::Snapshot(status_snapshot(
                1, 2,
            )))],
            vec![1],
        );
        assert_eq!(invalid, Err(SystemStatusCommandFailure::InvalidResponse));
        assert_eq!(requests.len(), 1);

        let (resync, requests, _) = run_status_script(
            SystemStatusCommand::SetMute { muted: true },
            vec![
                Ok(status_terminal(
                    "stale",
                    2,
                    SystemStatusTerminalKind::StaleGeneration,
                )),
                Err("fixture-disconnected"),
            ],
            vec![1],
        );
        assert_eq!(
            resync,
            Err(SystemStatusCommandFailure::ResyncTransport(
                "fixture-disconnected"
            ))
        );
        assert_eq!(requests.len(), 2);
    }

    #[test]
    fn win_e_is_shell_scoped_and_routes_only_to_verified_superexplorer_foreground() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "if shell {",
            "shell_hotkey::ShellHotkeys::start_with_wake",
            "request_superexplorer_foreground()",
            "focus_superexplorer_window(",
            "WindowAction::RestoreAndActivate",
            "build_win_e_launch(&resolved)",
            "build_default_launch(resolved)",
            "Some(pending.process_id)",
            "win-e:focus-timeout",
            "ShellHotkeyAction::ShowDesktop",
            "ShellHotkeyAction::CycleInput",
            "ShellHotkeyAction::OpenTaskView",
            "ShellHotkeyAction::OpenNetworkPower",
            "ShellHotkeyAction::OpenNotifications",
            "ShellHotkeyAction::OpenScreenSnip",
            "ShellHotkeyAction::ToggleStart",
            "open_screen_snipping_overlay()",
            "shell-hotkey:screen-snip-requested",
            "shell-hotkey:screen-snip-accepted",
            "shell-hotkey:screen-snip-captured",
            "shell-hotkey:screen-snip-cancelled",
            "superdesktop-screen-snip",
            "adjacent_input_profile_id",
        ] {
            assert!(
                production.contains(required),
                "missing Win+E route: {required}"
            );
        }
        for forbidden in [
            "explorer.exe /e",
            "ShellExecuteW",
            "keybd_event",
            "SendInput",
            "Ok(()) => trace_action(\"shell-hotkey:screen-snip-accepted\")",
        ] {
            assert!(
                !production.contains(forbidden),
                "delegated Win+E route: {forbidden}"
            );
        }
    }

    #[test]
    fn show_desktop_product_path_is_exact_identity_owned_and_never_delegates() {
        let source = include_str!("surface_runtime.rs");
        let implementation = source
            .split("fn run_show_desktop_cycle")
            .nth(1)
            .and_then(|tail| tail.split("fn task_hwnd").next())
            .expect("show desktop implementation source");
        for required in [
            "snapshot_task_windows()",
            "minimized_window_shelf.borrow().task_windows(windows)",
            "ShowDesktopPlan::Minimize",
            "ShowDesktopPlan::Restore",
            "apply_window_action_to_owned_identity",
            "WindowAction::Minimize",
            "WindowAction::Restore",
            "complete_minimize",
            "complete_restore",
        ] {
            assert!(
                implementation.contains(required),
                "missing owned route: {required}"
            );
        }
        for forbidden in [
            "explorer.exe",
            "Shell_TrayWnd",
            "ShellExperienceHost",
            "SystemSettings",
            "Win+D",
            "keybd_event",
            "SendInput",
        ] {
            assert!(
                !implementation.contains(forbidden),
                "forbidden show desktop delegation: {forbidden}"
            );
        }
    }

    #[test]
    fn taskbar_buttons_keep_their_opening_order() {
        let window = |application: &str, identity: &str| super::OwnedTaskWindow {
            hwnd_identity: 1,
            process_id: 1,
            window_identity: identity.into(),
            application_identity: application.into(),
            title: identity.into(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: false,
            foreground: false,
        };
        let order = |windows: Vec<super::OwnedTaskWindow>| {
            super::begin_task_arrangement(&windows, &[]);
            super::group_task_windows(
                windows, &[], false, 32, &mut super::TaskIconCache::default(), &BTreeSet::new(),
            )
            .into_iter()
            .map(|task| task.stable_id)
            .collect::<Vec<_>>()
        };
        assert_eq!(order(vec![window("m.exe", "m1")]), ["m1"]);
        assert_eq!(order(vec![window("a.exe", "a1"), window("m.exe", "m1")]), ["m1", "a1"]);
        // The Z order changes with activation and must not move the buttons.
        assert_eq!(
            order(vec![window("m.exe", "m2"), window("a.exe", "a1"), window("m.exe", "m1")]),
            ["m1", "m2", "a1"]
        );
        order(vec![window("a.exe", "a1")]);
        assert_eq!(order(vec![window("m.exe", "m3"), window("a.exe", "a1")]), ["a1", "m3"]);
        let many = (0..40).map(|index| window("m.exe", &format!("w{index:02}"))).collect();
        assert_eq!(order(many).len(), 40);
    }

    #[test]
    fn free_space_that_stops_short_of_the_taskbar_is_noticed() {
        let bounds = platform_win::common::monitor_dpi_start::ScreenRect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1600,
        };
        let mut monitor = MonitorRecord {
            device_name: "DISPLAY1".into(),
            primary: true,
            bounds: bounds.clone(),
            work_area: bounds,
            dpi_x: 120,
            dpi_y: 120,
        };
        let geometry = super::taskbar_physical_geometry_at(&monitor, true, 2, TaskbarEdge::Bottom);
        monitor.work_area.bottom = geometry.top;
        assert!(!super::work_area_misses_taskbar(&monitor, geometry, TaskbarEdge::Bottom));
        monitor.work_area.bottom = 940;
        assert!(super::work_area_misses_taskbar(&monitor, geometry, TaskbarEdge::Bottom));
        monitor.work_area.bottom = monitor.bounds.bottom;
        assert!(super::work_area_misses_taskbar(&monitor, geometry, TaskbarEdge::Bottom));
    }

    #[test]
    fn dragged_taskbar_buttons_change_places_and_keep_them() {
        let window = |application: &str, identity: &str| super::OwnedTaskWindow {
            hwnd_identity: 1,
            process_id: 1,
            window_identity: identity.into(),
            application_identity: application.into(),
            title: identity.into(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: false,
            foreground: false,
        };
        #[cfg(windows)]
        let pins = [r"C:\Apps\Pinned.exe".to_owned(), r"C:\Apps\Other.exe".to_owned()];
        #[cfg(not(windows))]
        let pins = ["/apps/Pinned.desktop".to_owned(), "/apps/Other.desktop".to_owned()];
        let open = || {
            vec![window("a.exe", "a1"), window("a.exe", "a2"), window("b.exe", "b1"), window("c.exe", "c1")]
        };
        let order = |windows: Vec<super::OwnedTaskWindow>| {
            super::begin_task_arrangement(&windows, &pins);
            super::group_task_windows(
                windows, &pins, false, 32, &mut super::TaskIconCache::default(), &BTreeSet::new(),
            )
            .into_iter()
            .map(|task| task.stable_id)
            .collect::<Vec<_>>()
        };
        let pinned = format!("{}{}", super::PINNED_TASK_PREFIX, pins[0]);
        let other = format!("{}{}", super::PINNED_TASK_PREFIX, pins[1]);
        assert_eq!(order(open()), [pinned.as_str(), other.as_str(), "a1", "a2", "b1", "c1"]);

        // A whole application moves in front of the one the pointer is over. The same request
        // again, sent before the buttons are drawn in their new places, changes nothing.
        assert!(super::move_task_button("c1", "a2", false));
        assert!(!super::move_task_button("c1", "a1", false));
        // The buttons are known in their new order before they are composed again.
        assert_eq!(
            super::arranged_task_buttons(),
            [pinned.as_str(), other.as_str(), "c1", "a1", "a2", "b1"]
        );
        assert_eq!(order(open()), [pinned.as_str(), other.as_str(), "c1", "a1", "a2", "b1"]);
        // Crossing the middle of a button puts the dragged one behind it, and back in front.
        assert!(super::move_task_button("c1", "a1", true));
        assert_eq!(order(open()), [pinned.as_str(), other.as_str(), "a1", "a2", "c1", "b1"]);
        assert!(super::move_task_button("c1", "a2", false));
        assert_eq!(order(open()), [pinned.as_str(), other.as_str(), "c1", "a1", "a2", "b1"]);
        // Windows of one application change places among themselves.
        assert!(super::move_task_button("a2", "a1", false));
        assert_eq!(
            super::arranged_task_buttons(),
            [pinned.as_str(), other.as_str(), "c1", "a2", "a1", "b1"]
        );
        assert_eq!(order(open()), [pinned.as_str(), other.as_str(), "c1", "a2", "a1", "b1"]);
        // A running application can stand between and before the pinned ones.
        assert!(super::move_task_button("b1", &pinned, false));
        assert!(!super::move_task_button("missing", "a1", false));
        assert_eq!(order(open()), ["b1", pinned.as_str(), other.as_str(), "c1", "a2", "a1"]);
        assert!(super::move_task_button(&pinned, &other, true));
        assert_eq!(order(open()), ["b1", other.as_str(), pinned.as_str(), "c1", "a2", "a1"]);
        assert_eq!(super::arranged_pins(&pins), [pins[1].clone(), pins[0].clone()]);

        // A closed application gives up its place. The others keep theirs.
        let without_c = || vec![window("a.exe", "a1"), window("a.exe", "a2"), window("b.exe", "b1")];
        assert_eq!(order(without_c()), ["b1", other.as_str(), pinned.as_str(), "a2", "a1"]);
        assert_eq!(order(open()), ["b1", other.as_str(), pinned.as_str(), "a2", "a1", "c1"]);
    }

    #[test]
    fn owned_shell_shelves_minimized_windows_before_grouping_and_retains_task_models() {
        let source = include_str!("surface_runtime.rs").replace("\r\n", "\n");
        let production = source.split("#[cfg(test)]").next().unwrap_or(&source);
        let visible = production
            .split("fn visible_tasks(")
            .nth(1)
            .and_then(|tail| tail.split("fn verification_state_tasks").next())
            .expect("visible task composition");
        let reconcile = visible
            .find("reconcile_minimized_window_shelf(shelf, &windows)")
            .expect("shelf reconciliation");
        let grouping = visible.find("let mut grouped").expect("task grouping");
        assert!(reconcile < grouping);
        for required in [
            "window.visible && !window.tool_window && !window.cloaked && !window.owned_transient",
            "minimized: group_size != 0 && windows.iter().all(|window| window.minimized)",
            "owns_session.then_some(&minimized_window_shelf)",
            "owns_session.then_some(&refresh_minimized_window_shelf)",
            "task:minimized-shelved",
            "report_error(\n            \"task:minimized-shelf\"",
            "Ok(TaskPrimaryOutcome::Minimized)",
            "reconcile_minimized_window_shelf_snapshot(minimized_window_shelf)",
            "shelf.borrow().task_windows(windows)",
        ] {
            assert!(
                production.contains(required),
                "missing shelf route: {required}"
            );
        }
        assert!(!visible.contains("SW_HIDE"));
    }

    #[test]
    fn taskbar_context_settings_mutate_exactly_one_supported_field() {
        let original = TaskbarSettings::default();
        let mut search = original.clone();
        assert!(apply_taskbar_context_setting(
            &mut search,
            TaskbarContextCommand::CycleSearchMode
        ));
        assert_eq!(search.search_mode, TaskbarSearchMode::Icon);
        assert_eq!(search.show_task_view, original.show_task_view);
        assert_eq!(search.locked, original.locked);

        let mut task_view = original.clone();
        assert!(apply_taskbar_context_setting(
            &mut task_view,
            TaskbarContextCommand::ToggleTaskView
        ));
        assert!(!task_view.show_task_view);
        assert_eq!(task_view.search_mode, original.search_mode);
        assert_eq!(task_view.locked, original.locked);

        let mut lock = original.clone();
        assert!(apply_taskbar_context_setting(
            &mut lock,
            TaskbarContextCommand::ToggleLockTaskbar
        ));
        assert!(!lock.locked);
        assert_eq!(lock.search_mode, original.search_mode);
        assert_eq!(lock.show_task_view, original.show_task_view);

        let mut non_setting = original.clone();
        assert!(!apply_taskbar_context_setting(
            &mut non_setting,
            TaskbarContextCommand::ShowDesktop
        ));
        assert_eq!(non_setting, original);
    }

    #[test]
    fn task_hover_preview_path_is_owned_delayed_and_exact_identity_resolved() {
        let source = include_str!("surface_runtime.rs");
        let implementation = source
            .split("fn preview_cards")
            .nth(1)
            .and_then(|tail| tail.split("fn progress_for_task").next())
            .expect("hover preview implementation source");
        for required in [
            "snapshot_task_windows()",
            "admit_live_preview",
            "HOVER_PREVIEW_DELAY_MS",
            "HOVER_PREVIEW_CLOSE_GRACE_MS",
            "can_open",
            "can_close",
            "TaskFlyoutView::new",
        ] {
            assert!(
                implementation.contains(required),
                "missing hover preview route: {required}"
            );
        }
        for forbidden in ["explorer.exe", "Shell_TrayWnd", "SendInput", "keybd_event"] {
            assert!(
                !implementation.contains(forbidden),
                "forbidden hover delegation: {forbidden}"
            );
        }
    }

    #[test]
    fn unavailable_status_providers_remain_independent() {
        let region = super::status(None);
        assert!(matches!(
            region.core.network,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
        assert!(matches!(
            region.core.volume,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
        assert!(matches!(
            region.core.muted,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
        assert!(matches!(
            region.core.input_language,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
        assert!(matches!(
            region.core.battery,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
        assert!(matches!(
            region.core.notifications,
            taskbar_ui::ProviderState::Unavailable(_)
        ));
    }

    #[test]
    fn product_start_source_is_exclusively_owned_in_every_mode() {
        let source = include_str!("surface_runtime.rs");
        let composition = include_str!("lib.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(product_start_composition_is_owned(source));
        assert_eq!(production.matches("StartView::new").count(), 1);
        assert!(!production.contains("if !shell"));
        assert!(!composition.contains("invoke_start_host_controlled"));
        assert!(!composition.contains("start-host-unavailable"));
        for forbidden in [
            "StartMenuExperienceHost",
            "SearchHost",
            "ShellExperienceHost",
            "explorer.exe",
        ] {
            assert!(!production.contains(forbidden));
        }
    }

    #[test]
    fn owned_start_guard_rejects_a_delegated_callback_fixture() {
        let delegated = r#"
            start: Rc::new(move |_| {
                platform_win::common::monitor_dpi_start::invoke_start_host_controlled();
            })
        "#;
        assert!(!product_start_composition_is_owned(delegated));
    }

    #[test]
    fn historical_platform_start_probe_remains_isolated_from_product_composition() {
        let adapter = include_str!("../../platform-win/src/common/monitor_dpi_start.rs");
        assert!(adapter.contains("invoke_start_host_controlled"));
        assert!(product_start_composition_is_owned(include_str!(
            "surface_runtime.rs"
        )));
    }

    #[test]
    fn taskbar_clock_samples_on_second_boundaries_and_resynchronizes() {
        use super::{LocalDateTime, TaskbarClock};
        use std::time::Duration;

        let start = Instant::now();
        let initial = LocalDateTime {
            year: 2026, month: 12, day: 19, hour: 23, minute: 59, second: 59,
        };
        let midnight = LocalDateTime {
            day: 20, hour: 0, minute: 0, second: 0, ..initial
        };
        let boundary = start + Duration::from_millis(220);
        let mut clock = TaskbarClock { local: initial, next_sample: boundary };
        assert!(!clock.refresh(start, false, || panic!("sampled before the next second")));
        assert!(clock.refresh(boundary, false, || (midnight, Duration::from_millis(980))));
        assert_eq!(clock.local, midnight);
        assert_eq!(clock.next_sample, boundary + Duration::from_millis(980));
        let system_change = boundary + Duration::from_millis(50);
        assert!(clock.refresh(system_change, true, || (initial, Duration::from_millis(500))));
        assert_eq!(clock.local, initial);
        assert!(!clock.refresh(system_change, true, || (initial, Duration::from_millis(500))));
    }

    #[test]
    fn taskbar_status_presents_visible_changes_instead_of_snapshot_timestamps() {
        let previous = status_snapshot(1, 1);
        let mut updated = previous.clone();
        updated.snapshot_generation = 2;
        let StatusAvailability::Available(clock) = &mut updated.clock else {
            panic!("missing clock fixture");
        };
        clock.unix_ms += 500;
        assert!(super::same_taskbar_status(Some(&previous), Some(&updated)));

        let StatusAvailability::Available(audio) = &mut updated.audio else {
            panic!("missing audio fixture");
        };
        audio.volume_percent = 41;
        assert!(!super::same_taskbar_status(Some(&previous), Some(&updated)));
        assert!(!super::same_taskbar_status(Some(&updated), None));
    }

    #[test]
    fn production_status_uses_platform_clock_and_refreshes_changed_values() {
        let source = include_str!("surface_runtime.rs");
        assert!(source.contains("taskbar_status::local_date_time()"));
        assert!(source.contains("second: local.second"));
        assert!(source.contains("taskbar_clock_locale()"));
        assert!(source.contains("SUPERDESKTOP_VERIFICATION_TASKBAR_ROWS"));
        assert!(source.contains("if view.status != current_status"));
        assert!(source.contains("view.status = current_status.clone()"));
        assert!(!source.contains("year: 2026,\n            month: 8,\n            day: 14,"));
    }

    #[test]
    fn input_profile_command_restores_owned_start_focus_without_mutating_composition() {
        let source = include_str!("surface_runtime.rs");
        let start = include_str!("../../taskbar-ui/src/start.rs");
        assert!(source.contains("start:ime-focus-restored"));
        assert!(source.contains("SystemStatusAction::ActivateInputProfile"));
        assert!(source.contains("let _ = start.update(app"));
        assert!(source.contains("window.activate_window();"));
        let search_text = start
            .split("fn render_search_text")
            .nth(1)
            .and_then(|tail| tail.split("pub fn with_categories").next())
            .expect("Start search text rendering");
        assert!(search_text.contains("self.model.displayed_query()"));
        assert!(search_text.contains("self.search_cursor_utf16()"));
        let status_callback = source
            .split("system_status: Rc::new")
            .nth(1)
            .and_then(|tail| tail.split("rendered: Rc::new").next())
            .expect("system status callback source");
        assert!(!status_callback.contains("composition"));
    }

    #[test]
    fn system_status_supervision_and_owned_flyouts_are_mode_independent() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert_eq!(
            production.matches("SystemStatusClient::adjacent()").count(),
            1
        );
        assert!(production.contains("run_status_command(command, &mut status_client"));
        assert!(production.contains("status:volume-coalesced"));
        assert!(production.contains("superdesktop-provider-refresh"));
        assert!(production.contains("status:restart-capacity-exhausted"));
        assert!(production.contains("status:owned-flyout-opened"));
        let callback = production
            .split("system_flyout: Rc::new")
            .nth(1)
            .and_then(|tail| tail.split("rendered: Rc::new").next())
            .expect("owned system flyout callback");
        assert!(!callback.contains("if shell"));
    }

    #[test]
    fn status_queue_coalesces_volume_without_reordering_other_commands() {
        use super::{MAX_QUEUED_STATUS_COMMANDS, SystemStatusCommands};

        let (commands, wake) = SystemStatusCommands::channel();
        commands.submit(SystemStatusCommand::SetVolume { volume_percent: 10 }).unwrap();
        commands.submit(SystemStatusCommand::SetVolume { volume_percent: 20 }).unwrap();
        commands.submit(SystemStatusCommand::SetMute { muted: true }).unwrap();
        commands.submit(SystemStatusCommand::SetVolume { volume_percent: 30 }).unwrap();
        assert!(wake.try_recv().is_ok());
        assert!(wake.try_recv().is_err());
        let mut pending = commands.pending.lock().unwrap();
        assert_eq!(pending.drain(..).collect::<Vec<_>>(), vec![
            SystemStatusCommand::SetVolume { volume_percent: 20 },
            SystemStatusCommand::SetMute { muted: true },
            SystemStatusCommand::SetVolume { volume_percent: 30 },
        ]);
        drop(pending);
        for _ in 0..MAX_QUEUED_STATUS_COMMANDS {
            commands.submit(SystemStatusCommand::RefreshWifi).unwrap();
        }
        assert_eq!(commands.submit(SystemStatusCommand::SetVolume { volume_percent: 100 }), Err("status-command-queue-full"));
    }

    #[test]
    fn stopping_status_worker_interrupts_its_wait() {
        use std::{sync::{atomic::Ordering, mpsc}, time::Duration};

        let (commands, wake) = super::SystemStatusCommands::channel();
        let (waiting, ready) = mpsc::channel();
        let (exited, done) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            waiting.send(()).unwrap();
            exited.send(wake.recv_timeout(Duration::from_secs(10)).is_ok()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        commands.stop();
        assert!(done.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
        assert!(commands.stopped.load(Ordering::Acquire));
        assert_eq!(
            commands.submit(SystemStatusCommand::RefreshWifi),
            Err("status-command-worker-unavailable")
        );
    }

    #[test]
    fn icon_cache_reuses_live_entries_prunes_stale_and_stays_bounded() {
        let mut cache = (0..ICON_CACHE_LIMIT + 4)
            .map(|index| (format!("icon:{index:04}"), None))
            .collect::<BTreeMap<_, _>>();
        let live = cache.keys().cloned().collect::<BTreeSet<_>>();
        prune_icon_cache(&mut cache, &live);
        assert_eq!(cache.len(), ICON_CACHE_LIMIT);
        let retained = cache.keys().next().unwrap().clone();
        prune_icon_cache(&mut cache, &std::iter::once(retained.clone()).collect());
        assert_eq!(cache.keys().cloned().collect::<Vec<_>>(), vec![retained]);
    }

    #[test]
    fn task_icon_source_edge_covers_maximum_monitor_dpi_and_clamps() {
        let monitor = |dpi_x, dpi_y| MonitorRecord {
            device_name: format!("dpi-{dpi_x}-{dpi_y}"),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi_x,
            dpi_y,
        };
        assert_eq!(super::task_icon_source_edge(&[]), 32);
        assert_eq!(super::task_icon_source_edge(&[monitor(0, 0)]), 32);
        assert_eq!(super::task_icon_source_edge(&[monitor(96, 96)]), 32);
        assert_eq!(super::task_icon_source_edge(&[monitor(144, 144)]), 36);
        assert_eq!(super::task_icon_source_edge(&[monitor(192, 192)]), 48);
        assert_eq!(
            super::task_icon_source_edge(&[monitor(96, 96), monitor(288, 240)]),
            64
        );
    }

    #[test]
    fn development_superexplorer_icon_source_is_discoverable_when_present() {
        let development_binary = std::env::current_exe().ok().and_then(|path| {
            path.ancestors()
                .find(|ancestor| {
                    ancestor
                        .file_name()
                        .is_some_and(|name| name == "SuperDesktop")
                })
                .and_then(Path::parent)
                .map(|root| root.join("target/release/SuperExplorer.exe"))
        });
        if development_binary.is_some_and(|path| path.is_file()) {
            let resolved = super::superexplorer_executable().unwrap();
            assert!(
                platform_win::common::icon::shell_icon_for_path(&resolved, 48).is_some(),
                "missing icon for {}",
                resolved.display()
            );
        }
    }

    #[test]
    fn fixed_desktop_entry_reserves_its_cell_and_rehomes_overlapping_items() {
        let nodes = vec![
            AccessibleNode::fixed_superexplorer("fixture", false, false),
            AccessibleNode {
                stable_id: "desktop-item:overlap".into(),
                name: "Overlap".into(),
                icon: None,
                role: "button",
                selected: false,
                focused: false,
                actions: Vec::new(),
                message_key: None,
            },
            AccessibleNode {
                stable_id: "desktop-item:next".into(),
                name: "Next".into(),
                icon: None,
                role: "button",
                selected: false,
                focused: false,
                actions: Vec::new(),
                message_key: None,
            },
            AccessibleNode {
                stable_id: "desktop-item:manual".into(),
                name: "Manual".into(),
                icon: None,
                role: "button",
                selected: false,
                focused: false,
                actions: Vec::new(),
                message_key: None,
            },
        ];
        let persisted = BTreeMap::from([
            ("desktop-item:overlap".into(), (10.0, 18.0)),
            ("desktop-item:next".into(), (8.0, 120.0)),
            ("desktop-item:manual".into(), (500.0, 64.0)),
        ]);
        let positions = reconcile_desktop_item_positions(&nodes, &persisted);
        assert_eq!(positions["desktop:fixture:superexplorer"], (8.0, 8.0));
        assert_eq!(positions["desktop-item:overlap"], (8.0, 120.0));
        assert_eq!(positions["desktop-item:next"], (8.0, 232.0));
        assert_eq!(positions["desktop-item:manual"], (500.0, 64.0));
    }

    #[test]
    fn start_geometry_defaults_left_centers_on_request_and_preserves_bottom_gap() {
        let monitor = MonitorRecord {
            device_name: "fixture".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1000,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let left_geometry = start_window_geometry(&monitor, false, 1, TaskbarAlignment::Left);
        let center_geometry = start_window_geometry(&monitor, false, 1, TaskbarAlignment::Center);
        let logical_width = 1920.0 / 1.75;
        let logical_bottom = 1000.0 / 1.75 - 40.0;
        assert_eq!(left_geometry.width, 820.0);
        assert!((left_geometry.left - 12.0).abs() < 0.01);
        assert!((center_geometry.left - (logical_width - 820.0) / 2.0).abs() < 0.01);
        assert!((logical_bottom - left_geometry.top - left_geometry.height - 12.0).abs() < 0.01);
        assert_eq!(left_geometry.top, center_geometry.top);
        assert_eq!(left_geometry.height, center_geometry.height);

        let mut small = monitor;
        small.work_area.right = 500;
        small.work_area.bottom = 400;
        small.dpi_x = 96;
        small.dpi_y = 96;
        let geometry = start_window_geometry(&small, false, 1, TaskbarAlignment::Left);
        assert_eq!((geometry.left, geometry.top), (12.0, 0.0));
        assert_eq!((geometry.width, geometry.height), (476.0, 348.0));
    }

    #[test]
    fn start_geometry_uses_matching_preview_and_shell_taskbar_anchors() {
        let monitor = MonitorRecord {
            device_name: "stale-work-area".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2020,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let preview = start_window_geometry(&monitor, false, 2, TaskbarAlignment::Left);
        let shell = start_window_geometry(&monitor, true, 2, TaskbarAlignment::Left);
        let preview_bottom = 2020.0 / 1.75 - 80.0 - 12.0;
        let shell_bottom = 2160.0 / 1.75 - 80.0 - 12.0;
        assert!((preview.top + preview.height - preview_bottom).abs() < 0.01);
        assert!((shell.top + shell.height - shell_bottom).abs() < 0.01);
        assert!((shell.top - preview.top - 80.0).abs() < 0.01);
    }

    #[test]
    fn start_geometry_matrix_preserves_windows_ratios_without_taskbar_overlap() {
        for dpi in [96, 144, 168, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: false,
                bounds: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2160,
                },
                work_area: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2040,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let scale = dpi as f32 / 96.0;
            let work_left = -3840.0 / scale;
            let work_top = -300.0 / scale;
            let work_width = 3840.0 / scale;
            for shell in [false, true] {
                for rows in 1..=3 {
                    for alignment in [TaskbarAlignment::Left, TaskbarAlignment::Center] {
                        let geometry = start_window_geometry(&monitor, shell, rows, alignment);
                        let taskbar_bottom = if shell { 2160.0 } else { 2040.0 } / scale;
                        let start_bottom = taskbar_bottom - 40.0 * rows as f32 - 12.0;
                        assert_eq!(geometry.width, 820.0_f32.min(work_width - 24.0));
                        assert_eq!(geometry.height, 820.0_f32.min(start_bottom - work_top));
                        let expected_left = match alignment {
                            TaskbarAlignment::Left => work_left + 12.0,
                            TaskbarAlignment::Center => {
                                work_left + (work_width - geometry.width) / 2.0
                            }
                        };
                        assert!((geometry.left - expected_left).abs() < 0.01);
                        assert!(geometry.top >= work_top);
                        assert!((geometry.top + geometry.height - start_bottom).abs() < 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn start_geometry_clamps_both_alignments_inside_extremely_narrow_work_area() {
        let monitor = MonitorRecord {
            device_name: "narrow-offset".into(),
            primary: false,
            bounds: ScreenRect {
                left: 300,
                top: 100,
                right: 310,
                bottom: 500,
            },
            work_area: ScreenRect {
                left: 300,
                top: 100,
                right: 310,
                bottom: 460,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        for alignment in [TaskbarAlignment::Left, TaskbarAlignment::Center] {
            let geometry = start_window_geometry(&monitor, false, 1, alignment);
            assert_eq!(geometry.width, 1.0);
            assert!(geometry.left >= 300.0);
            assert!(geometry.left + geometry.width <= 310.0);
        }
    }

    #[test]
    fn start_geometry_saved_size_is_dpi_independent_and_clamped_to_current_monitor() {
        for dpi in [96, 120, 144, 168, 192] {
            let scale = dpi as f32 / 96.0;
            let monitor = MonitorRecord {
                device_name: format!("saved-{dpi}"),
                primary: dpi == 96,
                bounds: ScreenRect {
                    left: 0,
                    top: 0,
                    right: (1920.0 * scale) as i32,
                    bottom: (1080.0 * scale) as i32,
                },
                work_area: ScreenRect {
                    left: 0,
                    top: 0,
                    right: (1920.0 * scale) as i32,
                    bottom: (1000.0 * scale) as i32,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let saved = start_window_geometry_with_size(
                &monitor,
                false,
                1,
                TaskbarAlignment::Center,
                Some(812),
                Some(634),
            );
            assert_eq!((saved.width, saved.height), (812.0, 634.0));
            assert!((saved.left - (1920.0 - 812.0) / 2.0).abs() < 0.01);

            let minimum = normalized_start_window_size(&monitor, false, 1, Some(1), Some(1));
            assert_eq!((minimum.width, minimum.height), (420.0, 360.0));
            let maximum =
                normalized_start_window_size(&monitor, false, 3, Some(u16::MAX), Some(u16::MAX));
            let limits = start_window_size_limits(&monitor, false, 3);
            assert_eq!(maximum, limits.maximum);
        }
    }

    #[test]
    fn start_resize_source_is_native_bounded_and_atomically_persisted() {
        let source = include_str!("surface_runtime.rs");
        let options = source
            .split("fn start_options")
            .nth(1)
            .and_then(|tail| tail.split("enum PreviewOpenSource").next())
            .expect("Start window options");
        for required in [
            "is_resizable: true",
            "is_movable: false",
            "window_min_size: Some",
            "start_window_geometry_with_size",
        ] {
            assert!(
                options.contains(required),
                "missing Start option: {required}"
            );
        }
        for required in [
            "settings.start.width_dip",
            "settings.start.height_dip",
            "normalized_start_window_size",
            "attach_resize_observers",
            "flush_window_size",
            "start:size-persisted",
            "start:size-persist-failed",
            "resize_store.borrow_mut().save",
        ] {
            assert!(
                source.contains(required),
                "missing Start persistence route: {required}"
            );
        }
    }

    #[test]
    fn taskbar_preview_and_shell_keep_distinct_bottom_anchors_at_175_percent() {
        let monitor = MonitorRecord {
            device_name: "fixture".into(),
            primary: true,
            bounds: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1040,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let preview = taskbar_physical_geometry(&monitor, false, 2);
        assert_eq!(
            (preview.bottom, preview.height, preview.top),
            (1040, 140, 900)
        );
        let shell = taskbar_physical_geometry(&monitor, true, 3);
        assert_eq!((shell.bottom, shell.height, shell.top), (1080, 210, 870));
        assert_eq!((shell.left, shell.width), (-1920, 1920));
        assert_eq!(taskbar_physical_geometry(&monitor, true, 0).height, 70);
        assert_eq!(taskbar_physical_geometry(&monitor, true, 99).height, 210);
    }

    #[test]
    fn preview_taskbar_reanchors_when_work_area_expands_after_explorer_exit() {
        let mut monitor = MonitorRecord {
            device_name: "primary".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        let before = taskbar_physical_geometry(&monitor, false, 1);
        monitor.work_area.bottom = monitor.bounds.bottom;
        let after = taskbar_physical_geometry(&monitor, false, 1);
        assert_eq!(before.bottom, 1040);
        assert_eq!(after.bottom, 1080);
        assert_eq!(after.top, 1040);
        assert!(!super::taskbar_uses_monitor_bounds(false, || Ok(true)));
        assert!(super::taskbar_uses_monitor_bounds(false, || Ok(false)));
        assert!(super::taskbar_uses_monitor_bounds(true, || {
            panic!("the owned shell uses monitor bounds without checking for Explorer")
        }));
    }

    #[test]
    fn taskbar_geometry_retries_failed_moves_and_rechecks_a_reconnected_display() {
        use platform_win::common::monitor_dpi_start::VirtualTopologyAdapter;

        let primary = MonitorRecord {
            device_name: "primary".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        let secondary = MonitorRecord {
            device_name: "secondary".into(),
            primary: false,
            bounds: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1040,
            },
            dpi_x: 120,
            dpi_y: 120,
        };
        let mut topology = VirtualTopologyAdapter::new(vec![primary, secondary.clone()]).unwrap();
        let names = [secondary.device_name.clone()];
        let original = taskbar_physical_geometry(&secondary, false, 1);
        let mut applied = [Some(original)];
        let updates = |topology: &VirtualTopologyAdapter, applied: &mut [_]| {
            super::taskbar_geometry_updates(&topology.snapshot().monitors, &names, applied, false, 1, super::TaskbarEdge::Bottom)
        };

        let unchanged = updates(&topology, &mut applied)[0].clone().unwrap();
        assert_eq!(unchanged.monitor, secondary);
        assert_eq!(unchanged.placement, None);
        topology.remove(&secondary.device_name).unwrap();
        assert_eq!(updates(&topology, &mut applied), [None]);
        assert_eq!(applied, [None]);
        let runtime = super::TaskbarAutoHideRuntime {
            monitor: std::sync::Arc::new(std::sync::Mutex::new(Some(secondary.clone()))),
            state: std::rc::Rc::new(std::cell::RefCell::new(taskbar_ui::AutoHideState::Visible)),
            enabled: Default::default(),
            visibility_hold: std::rc::Rc::new(|| false),
            fast_hidden: Default::default(),
            fast_enabled: Default::default(),
            fast_rows: Default::default(),
            top_edge: Default::default(),
            stop_reveal_worker: Default::default(),
            reveal_worker: Default::default(),
            restore_appbar: Default::default(),
        };
        super::apply_taskbar_monitor_update(&runtime, 0, None, &mut applied[0], &mut [], &TaskbarSettings::default())
            .unwrap();
        assert!(runtime.current_monitor().is_none());
        let mut reconnected = secondary.clone();
        reconnected.bounds.left = 1920;
        reconnected.bounds.right = 3840;
        reconnected.work_area.left = 1920;
        reconnected.work_area.right = 3840;
        let new_placement = taskbar_physical_geometry(&reconnected, false, 1);
        topology.add(reconnected.clone()).unwrap();
        for _ in 0..2 {
            let restored = updates(&topology, &mut applied)[0].clone().unwrap();
            assert_eq!(restored.monitor, reconnected);
            assert_eq!(restored.placement, Some(new_placement));
            assert!(super::apply_taskbar_monitor_update(
                &runtime,
                0,
                Some(&restored),
                &mut applied[0],
                &mut [],
                &TaskbarSettings::default(),
            ).is_err());
            assert!(runtime.current_monitor().is_none());
        }
        applied[0] = Some(new_placement);
        topology.set_dpi(&secondary.device_name, 168, 168).unwrap();
        let resized = updates(&topology, &mut applied)[0]
            .as_ref()
            .unwrap()
            .placement
            .unwrap();
        assert_eq!((resized.left, resized.top, resized.height), (1920, 970, 70));
        let original_start = start_window_geometry(&secondary, false, 1, TaskbarAlignment::Left);
        let reconnected_start = start_window_geometry(&reconnected, false, 1, TaskbarAlignment::Left);
        let reconnected_two_rows = start_window_geometry(&reconnected, false, 2, TaskbarAlignment::Left);
        assert!(original_start.left < 0.0 && reconnected_start.left > 0.0);
        let anchor = gpui::point(gpui::px(24.0), gpui::px(0.0));
        let (old_context, _, _, _) = super::taskbar_context_placement(&secondary, false, 1, anchor);
        let (new_context, _, _, _) = super::taskbar_context_placement(&reconnected, false, 1, anchor);
        assert!(old_context < 0.0 && new_context > 0.0);
        assert!(
            (reconnected_start.top + reconnected_start.height)
                - (reconnected_two_rows.top + reconnected_two_rows.height)
                >= taskbar_ui::WindowsGuiMetrics::taskbar_height(2)
                    - taskbar_ui::WindowsGuiMetrics::taskbar_height(1)
                    - 0.01
        );
    }

    #[test]
    fn popup_slots_end_read_borrows_before_mutation_and_start_panics_are_contained() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "guard_ui_action(\"start\"",
            "let existing_start = *start_window_for_taskbar.borrow()",
            "let existing_task_view = *task_view_window_for_taskbar.borrow()",
            "let existing_jump_list = *jump_list_window_for_taskbar.borrow()",
            "let existing_context = *context_window_for_taskbar.borrow()",
            "let existing_settings = *settings_slot_for_action.borrow()",
            "let (start_alignment, start_categories, start_taskbar_rows,",
            "settings.taskbar.alignment,",
            "start_options(",
            "ShellHotkeyAction::OpenSearch",
            "ShellHotkeyAction::ToggleStart",
            "Rc::clone(&callbacks.start)",
            "LauncherInvocation::FocusSearch",
            "view.focus_search(window, cx)",
            "callback(invocation, app)",
            "shell-hotkey:start-toggle",
            "no live taskbar Start callback is available",
            "taskbar:monitor-geometry-reconciled",
            "\"taskbar:monitor-geometry\"",
        ] {
            assert!(
                production.contains(required),
                "missing lifecycle guard: {required}"
            );
        }
        for forbidden in [
            "if let Some(existing) = *start_window_for_taskbar.borrow()",
            "if let Some(existing) = *task_view_window_for_taskbar.borrow()",
            "if let Some(existing) = *jump_list_window_for_taskbar.borrow()",
            "if let Some(existing) = *context_window_for_taskbar.borrow()",
            "if let Some(existing) = *settings_slot_for_action.borrow()",
        ] {
            assert!(
                !production.contains(forbidden),
                "borrow can panic: {forbidden}"
            );
        }
    }

    #[test]
    fn task_context_cancels_preview_before_every_fallible_resolution_path() {
        let source = include_str!("surface_runtime.rs");
        let callback = source
            .split("task_context: Rc::new")
            .nth(1)
            .and_then(|tail| tail.split("taskbar_context: Rc::new").next())
            .expect("task context callback source");
        let cancel = callback
            .find("hover_preview_for_context.borrow_mut().cancel()")
            .expect("preview generation cancellation");
        let remove = callback
            .find("flyout_window_for_context.borrow_mut().take()")
            .expect("visible preview removal");
        let snapshot = callback
            .find("snapshot_task_windows()")
            .expect("task snapshot");
        let provider = callback
            .find("query_jump_list(")
            .expect("Jump List provider query");
        assert!(cancel < remove && remove < snapshot && snapshot < provider);
        assert!(callback.contains("active_preview_for_context.set(0)"));
    }

    #[test]
    fn async_runtime_updates_are_fallible_and_preserve_existing_gpui_api() {
        let gpui = include_str!("../../../vendor/gpui/src/app/async_context.rs");
        for required in [
            "pub fn try_update<R>",
            "app.try_borrow_mut()?",
            "bail!(\"app is quitting\")",
            "pub fn update<R>",
        ] {
            assert!(
                gpui.contains(required),
                "missing fallible GPUI API: {required}"
            );
        }

        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for forbidden in [
            "async_app.update(",
            "transfer_app.update(",
            "auto_hide_app.update(",
            "refresh_app.update(",
        ] {
            assert!(
                !production.contains(forbidden),
                "panic-prone async update remains: {forbidden}"
            );
        }
        for required in [
            "task-preview:close-update",
            "task-preview:pointer-monitor-update",
            "task-preview:open-update",
            "desktop:transfer-update",
            "taskbar:auto-hide-update",
            "taskbar:refresh-update",
            "shutdown:async-update-retry",
        ] {
            assert!(
                production.contains(required),
                "missing rejection trace: {required}"
            );
        }
    }

    #[test]
    fn every_independent_context_popup_uses_one_time_fail_closed_promotion() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let helper = production
            .split("fn promote_owned_context_popup")
            .nth(1)
            .and_then(|tail| tail.split("fn guard_ui_action").next())
            .expect("context popup promotion helper");
        assert!(helper.contains("and_then(promote_owned_popup_topmost)"));
        assert!(helper.contains("window.remove_window()"));
        assert!(helper.contains("report_error"));
        for forbidden in ["loop {", "timer(", "sleep(", "spawn("] {
            assert!(
                !helper.contains(forbidden),
                "recurring promotion: {forbidden}"
            );
        }
        assert_eq!(
            production.matches("promote_owned_context_popup(").count(),
            4
        );
        for required in [
            "\"taskbar:jump-list\"",
            "\"taskbar:context\"",
            "\"status:context\"",
            "{kind}:topmost-established",
        ] {
            assert!(
                production.contains(required),
                "missing promoted route: {required}"
            );
        }
    }

    #[test]
    fn appbar_unavailable_is_degraded_geometry_not_terminal_failure() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let fallback = production
            .split("if !appbar_available")
            .nth(1)
            .and_then(|tail| tail.split("} else if").next())
            .expect("AppBar fallback branch");
        assert!(fallback.contains("taskbar:appbar-unavailable-owned-shell"));
        assert!(fallback.contains("taskbar:appbar-fallback-geometry-active"));
        assert!(!fallback.contains("SuperDesktop warning [taskbar:appbar]"));
        assert!(!fallback.contains("eprintln!"));
        assert!(!fallback.contains("return"));
        assert!(!fallback.contains("app.quit"));
        assert!(production.contains("refresh_foreground"));
        assert!(production.contains("taskbar:refresh-update"));
    }

    #[test]
    fn explorer_aligned_local_commands_have_one_pin_and_one_final_close() {
        let dormant = super::taskbar_local_commands(true, None, 0);
        assert_eq!(
            dormant.iter().map(|command| command.id.0.as_str()).collect::<Vec<_>>(),
            ["local:taskbar-open", "local:taskbar-pin"]
        );

        let single = super::taskbar_local_commands(false, Some(false), 1);
        let single_labels = single
            .iter()
            .map(|command| command.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            single_labels,
            ["Minimize", "Maximize", "Pin to taskbar", "Close window"]
        );
        assert_eq!(
            single
                .iter()
                .filter(|command| command.id.0.contains("close"))
                .count(),
            1
        );

        let grouped = super::taskbar_local_commands(true, Some(true), 2);
        let grouped_labels = grouped
            .iter()
            .map(|command| command.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            grouped_labels,
            [
                "Minimize",
                "Maximize",
                "Unpin from taskbar",
                "Close all windows"
            ]
        );
        assert!(!grouped[0].enabled);
        assert_eq!(
            grouped
                .iter()
                .filter(|command| command.id.0.contains("close"))
                .count(),
            1
        );

        let source = include_str!("surface_runtime.rs");
        assert!(source.contains("Err(_) => false"));
        assert!(source.contains("taskbar:jump-list-action-rejected"));
    }

    #[test]
    fn taskbar_context_geometry_clamps_to_monitor_and_settings_fit_work_area() {
        let monitor = MonitorRecord {
            device_name: "fixture".into(),
            primary: true,
            bounds: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: -1920,
                top: 0,
                right: 0,
                bottom: 1040,
            },
            dpi_x: 144,
            dpi_y: 144,
        };
        let (left, top, width, height) =
            super::taskbar_context_placement(&monitor, false, 2, point(px(9_999.), px(0.)));
        assert!(left >= -1280.0);
        assert!(left + width <= 0.0);
        assert_eq!(top, 223.33331);
        assert_eq!(height, super::WindowsGuiMetrics::TASKBAR_CONTEXT_HEIGHT);
        let settings = super::taskbar_settings_options(&monitor);
        let Some(WindowBounds::Windowed(settings)) = settings.window_bounds else {
            panic!("bounds")
        };
        let logical_work_width = (monitor.work_area.right - monitor.work_area.left) as f32 / 1.5;
        let logical_work_height = (monitor.work_area.bottom - monitor.work_area.top) as f32 / 1.5;
        assert_eq!(settings.size.width.as_f32(), 1100.0);
        assert!((settings.size.height.as_f32() - logical_work_height).abs() < 0.01);
        assert!(settings.size.width.as_f32() <= logical_work_width);
        assert!(settings.size.height.as_f32() <= logical_work_height);
    }

    #[test]
    fn taskbar_settings_geometry_is_logical_once_across_dpi_and_small_monitors() {
        for dpi in [96, 120, 144, 168, 192, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: true,
                bounds: ScreenRect {
                    left: -1920,
                    top: 0,
                    right: 1920,
                    bottom: 2160,
                },
                work_area: ScreenRect {
                    left: -1920,
                    top: 0,
                    right: 1920,
                    bottom: 2040,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let (_, _, width, height) = super::taskbar_settings_placement(&monitor);
            let scale = dpi as f32 / 96.0;
            assert!(width <= 3840.0 / scale);
            assert!(height <= 2040.0 / scale);
            assert!(width <= 1100.0);
            assert!(height <= 860.0);
        }
        let compact = MonitorRecord {
            device_name: "compact".into(),
            primary: false,
            bounds: ScreenRect {
                left: -500,
                top: -300,
                right: 0,
                bottom: 100,
            },
            work_area: ScreenRect {
                left: -500,
                top: -300,
                right: 0,
                bottom: 100,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        let (left, top, width, height) = super::taskbar_settings_placement(&compact);
        assert_eq!((left, top, width, height), (-500.0, -300.0, 500.0, 400.0));
        let source = include_str!("surface_runtime.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let options = source
            .split("fn taskbar_settings_options")
            .nth(1)
            .and_then(|tail| tail.split("fn taskbar_settings_placement").next())
            .unwrap();
        assert!(!options.contains("* scale"));
        assert!(options.contains("size(px(width), px(height))"));
    }

    #[test]
    fn notification_overflow_uses_logical_bounds_and_reserves_owned_taskbar() {
        let monitor = MonitorRecord {
            device_name: "fixture".into(),
            primary: false,
            bounds: ScreenRect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 1000,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let bounds = super::notification_overflow_bounds(&monitor, false, 24, 2);
        assert_eq!(bounds.width, 344.0);
        assert_eq!(bounds.height, 216.0);
        assert!((bounds.left + bounds.width - (-8.0)).abs() < 0.01);
        assert!((bounds.top + bounds.height - (1000.0 / 1.75 - 88.0)).abs() < 0.01);
        assert!(bounds.left >= monitor.work_area.left as f32 / 1.75);
        assert!(bounds.top >= monitor.work_area.top as f32 / 1.75);

        let constrained = MonitorRecord {
            work_area: ScreenRect {
                left: -100,
                top: 0,
                right: 300,
                bottom: 220,
            },
            dpi_x: 480,
            dpi_y: 480,
            ..monitor
        };
        let bounds = super::notification_overflow_bounds(&constrained, false, usize::MAX, 3);
        assert!(bounds.width <= 80.0);
        assert!(bounds.height <= 1.0);
        assert!(bounds.left >= -20.0 && bounds.top >= 0.0);
        assert!(bounds.left + bounds.width <= 60.0);
        assert!(bounds.top + bounds.height <= 1.0);
    }

    #[test]
    fn notification_show_all_admits_empty_and_complete_snapshots_without_delegation() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "notification_overflow: Rc::new(move |nodes, app|",
            "notification_overflow_options(",
            "nodes.len()",
            "NotificationOverflowView::new",
            "notification:owned-overflow-opened",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
        assert!(!production.contains("if nodes.is_empty()"));
        assert!(!production.contains("Shell_TrayWnd"));
    }

    #[test]
    fn notification_overflow_geometry_matrix_tracks_mode_rows_and_icon_grid() {
        for dpi in [96, 144, 168, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: false,
                bounds: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2160,
                },
                work_area: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2020,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let scale = dpi as f32 / 96.0;
            for shell in [false, true] {
                for taskbar_rows in 1..=3 {
                    for (icons, grid_rows) in [(1, 1), (6, 1), (7, 2), (20, 4), (36, 6), (99, 6)] {
                        let geometry = super::notification_overflow_bounds(
                            &monitor,
                            shell,
                            icons,
                            taskbar_rows,
                        );
                        let taskbar_bottom = if shell { 2160.0 } else { 2020.0 } / scale;
                        let panel_bottom = taskbar_bottom - 40.0 * taskbar_rows as f32 - 8.0;
                        assert_eq!(geometry.width, 344.0);
                        assert_eq!(geometry.height, 24.0 + 48.0 * grid_rows as f32);
                        assert!((geometry.top + geometry.height - panel_bottom).abs() < 0.01);
                        assert!(geometry.left >= -3840.0 / scale);
                        assert!(geometry.left + geometry.width <= -8.0 + 0.01);
                        assert!(geometry.top >= -300.0 / scale);
                    }
                }
            }
        }
    }

    #[test]
    fn jump_list_geometry_is_source_anchored_content_sized_and_mode_aware() {
        let monitor = MonitorRecord {
            device_name: "fixture".into(),
            primary: false,
            bounds: ScreenRect {
                left: -3840,
                top: 0,
                right: 0,
                bottom: 2160,
            },
            work_area: ScreenRect {
                left: -3840,
                top: 0,
                right: 0,
                bottom: 2020,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let scale = 1.75;
        let preview = super::jump_list_geometry(&monitor, false, 2, Some(-1920), 2, 1);
        let shell = super::jump_list_geometry(&monitor, true, 2, Some(-1920), 2, 1);
        assert_eq!((preview.width, preview.height), (360.0, 98.0));
        assert!((preview.left + preview.width / 2.0 - (-1920.0 / scale)).abs() < 0.01);
        assert!((shell.top - preview.top - 80.0).abs() < 0.01);

        for dpi in [96, 144, 168, 216] {
            let scaled = MonitorRecord {
                dpi_x: dpi,
                dpi_y: dpi,
                ..monitor.clone()
            };
            for shell in [false, true] {
                for rows in 1..=3 {
                    for (entries, groups) in [(0, 0), (2, 1), (8, 3), (100, 4)] {
                        let left = super::jump_list_geometry(
                            &scaled,
                            shell,
                            rows,
                            Some(-3839),
                            entries,
                            groups,
                        );
                        let right = super::jump_list_geometry(
                            &scaled,
                            shell,
                            rows,
                            Some(-1),
                            entries,
                            groups,
                        );
                        let fallback =
                            super::jump_list_geometry(&scaled, shell, rows, None, entries, groups);
                        assert!(left.left >= scaled.work_area.left as f32 / (dpi as f32 / 96.0));
                        assert!(right.left + right.width <= 0.01);
                        assert!(fallback.height <= 480.0 && fallback.height >= 1.0);
                        assert!(fallback.top >= 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn system_flyout_geometry_reserves_owned_taskbar_and_clamps_every_monitor_origin() {
        let reference = MonitorRecord {
            device_name: "reference".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let geometry = super::system_flyout_geometry(
            &reference,
            false,
            super::SystemFlyoutKind::Calendar,
            1,
            (0, 0),
            10,
            2,
        );
        let logical_right = 1920.0 / 1.75;
        let logical_bottom = 1080.0 / 1.75;
        assert_eq!(geometry.width, 380.0);
        assert!((geometry.height - (logical_bottom - 88.0)).abs() < 0.01);
        assert!((geometry.left + geometry.width - (logical_right - 8.0)).abs() < 0.01);
        assert!((geometry.top + geometry.height - (logical_bottom - 88.0)).abs() < 0.01);

        let negative = MonitorRecord {
            device_name: "negative".into(),
            primary: false,
            bounds: ScreenRect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: 1080,
            },
            ..reference.clone()
        };
        let geometry = super::system_flyout_geometry(
            &negative,
            false,
            super::SystemFlyoutKind::Input,
            64,
            (0, 0),
            0,
            3,
        );
        assert!(geometry.left >= -1920.0 / 1.75);
        assert!(geometry.top >= -200.0 / 1.75);
        assert!(geometry.left + geometry.width <= -8.0);
        assert!(geometry.top + geometry.height <= 1080.0 / 1.75 - 128.0);

        let constrained = MonitorRecord {
            device_name: "constrained".into(),
            bounds: ScreenRect {
                left: -100,
                top: 0,
                right: 300,
                bottom: 220,
            },
            work_area: ScreenRect {
                left: -100,
                top: 0,
                right: 300,
                bottom: 220,
            },
            dpi_x: 480,
            dpi_y: 480,
            ..reference
        };
        let geometry = super::system_flyout_geometry(
            &constrained,
            false,
            super::SystemFlyoutKind::Calendar,
            1,
            (0, 0),
            100,
            3,
        );
        assert!(geometry.width >= 1.0 && geometry.height >= 1.0);
        assert!(geometry.left >= -20.0 && geometry.top >= 0.0);
        assert!(geometry.left + geometry.width <= 60.0);
        assert!(geometry.top + geometry.height <= 44.0);

        for dpi in [96, 120, 144, 168, 192, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: true,
                bounds: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
                work_area: ScreenRect {
                    left: 0,
                    top: 0,
                    right: 3840,
                    bottom: 2160,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let scale = dpi as f32 / 96.0;
            for rows in 1..=3 {
                let geometry = super::system_flyout_geometry(
                    &monitor,
                    false,
                    super::SystemFlyoutKind::Calendar,
                    1,
                    (0, 0),
                    100,
                    rows,
                );
                assert!(geometry.left >= 0.0 && geometry.top >= 0.0);
                assert!(geometry.left + geometry.width <= 3840.0 / scale);
                assert!(geometry.top + geometry.height <= 2160.0 / scale);
                assert!(geometry.height <= 720.0);
            }
        }
    }

    #[test]
    fn volume_flyout_grows_with_audio_device_lists_and_caps_long_ones() {
        assert_eq!(super::volume_flyout_height((0, 0)), 184.0);
        // One titled list: separator, title, one row per device.
        assert_eq!(super::volume_flyout_height((2, 0)), 184.0 + 12.0 + 30.0 + 80.0);
        assert_eq!(super::volume_flyout_height((0, 1)), 184.0 + 12.0 + 30.0 + 40.0);
        assert_eq!(super::volume_flyout_height((2, 1)), 184.0 + 12.0 + 60.0 + 120.0);
        // Beyond eight rows the lists scroll, so the flyout stops growing.
        assert_eq!(
            super::volume_flyout_height((32, 32)),
            super::volume_flyout_height((5, 3))
        );
        let monitor = MonitorRecord {
            device_name: "volume-devices".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        let geometry = super::system_flyout_geometry(
            &monitor,
            true,
            super::SystemFlyoutKind::Volume,
            1,
            (2, 1),
            0,
            1,
        );
        assert_eq!(geometry.height, super::volume_flyout_height((2, 1)));
    }

    #[test]
    fn system_flyout_geometry_uses_exact_preview_and_shell_taskbar_anchors() {
        let monitor = MonitorRecord {
            device_name: "stale-work-area".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2160,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 3840,
                bottom: 2020,
            },
            dpi_x: 168,
            dpi_y: 168,
        };
        let preview = super::system_flyout_geometry(
            &monitor,
            false,
            super::SystemFlyoutKind::Volume,
            1,
            (0, 0),
            0,
            2,
        );
        let shell =
            super::system_flyout_geometry(&monitor, true, super::SystemFlyoutKind::Volume, 1, (0, 0), 0, 2);
        let scale = 1.75;
        let preview_bottom = 2020.0 / scale - 80.0 - 8.0;
        let shell_bottom = 2160.0 / scale - 80.0 - 8.0;
        assert!((preview.top + preview.height - preview_bottom).abs() < 0.01);
        assert!((shell.top + shell.height - shell_bottom).abs() < 0.01);
        assert!((shell.top - preview.top - 80.0).abs() < 0.01);
    }

    #[test]
    fn system_flyout_geometry_matrix_preserves_windows_logical_ratios() {
        let kinds: [(super::SystemFlyoutKind, f32, f32); 4] = [
            (super::SystemFlyoutKind::Input, 360.0, 224.0),
            (super::SystemFlyoutKind::Volume, 360.0, 184.0),
            (super::SystemFlyoutKind::NetworkPower, 360.0, 640.0),
            (super::SystemFlyoutKind::Calendar, 380.0, 520.0),
        ];
        for dpi in [96, 144, 168, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: false,
                bounds: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2160,
                },
                work_area: ScreenRect {
                    left: -3840,
                    top: -300,
                    right: 0,
                    bottom: 2040,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let scale = dpi as f32 / 96.0;
            let work_left = -3840.0 / scale;
            let work_right = 0.0;
            let work_top = -300.0 / scale;
            for shell in [false, true] {
                for rows in 1..=3 {
                    let taskbar_bottom = if shell { 2160.0 } else { 2040.0 } / scale;
                    let popup_bottom = taskbar_bottom - 40.0 * rows as f32 - 8.0;
                    for (kind, preferred_width, preferred_height) in kinds {
                        let geometry =
                            super::system_flyout_geometry(&monitor, shell, kind, 2, (0, 0), 0, rows);
                        assert_eq!(geometry.width, preferred_width);
                        assert_eq!(
                            geometry.height,
                            preferred_height.min(popup_bottom - work_top)
                        );
                        assert!(geometry.left >= work_left);
                        assert!(geometry.left + geometry.width <= work_right + 0.01);
                        assert!(geometry.top >= work_top);
                        assert!((geometry.top + geometry.height - popup_bottom).abs() < 0.01);
                    }
                }
            }
        }
    }

    #[test]
    fn wifi_actions_map_to_exact_typed_commands_without_claiming_observation() {
        assert_eq!(
            super::system_status_command(taskbar_ui::SystemStatusAction::OpenLanguagePreferences),
            shell_provider_protocol::SystemStatusCommand::OpenLanguagePreferences
        );
        assert_eq!(
            super::system_status_command(taskbar_ui::SystemStatusAction::RefreshWifi),
            shell_provider_protocol::SystemStatusCommand::RefreshWifi
        );
        assert_eq!(
            super::system_status_command(taskbar_ui::SystemStatusAction::ConnectWifi {
                interface_id: "interface-1".into(),
                profile_name: "profile-1".into(),
            }),
            shell_provider_protocol::SystemStatusCommand::ConnectWifi {
                interface_id: "interface-1".into(),
                profile_name: "profile-1".into(),
            }
        );
        assert_eq!(
            super::system_status_command(taskbar_ui::SystemStatusAction::DisconnectWifi {
                interface_id: "interface-2".into(),
            }),
            shell_provider_protocol::SystemStatusCommand::DisconnectWifi {
                interface_id: "interface-2".into(),
            }
        );
    }

    #[test]
    fn taskbar_clock_uses_live_catalog_not_zh_en_helper() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(production.contains("live_desktop_catalog()"));
        assert!(!production.contains("ClockLocale"));
        assert!(!production.contains("clock_locale_from_tag"));
    }

    #[test]
    fn system_flyout_composition_is_explicit_truthful_and_never_delegates() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "system_flyout_presentation(live_desktop_catalog(), app.window_appearance())",
            "SystemFlyoutPresentation::new",
            "resolve_desktop_locale(",
            "system_flyout_geometry(",
            "system_flyout_settings.borrow().taskbar.rows",
            "SystemFlyoutView::new",
            "status:owned-flyout-opened",
            "status:flyout-dismissed",
            "status:flyout-open-failed",
            "apply_system_status_action(",
            "NotificationCenterAction::Dismiss",
            "NotificationCenterAction::ClearAll",
            "dismiss_notification(",
            "clear_notifications(",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
        for forbidden in [
            "explorer.exe",
            "Shell_TrayWnd",
            "StartMenuExperienceHost",
            "ShellExperienceHost",
            "QuickSettings",
            "SystemSettings",
            "ms-settings:",
            "ms-settings:",
        ] {
            assert!(!production.contains(forbidden), "delegated {forbidden}");
        }
    }

    #[test]
    fn owned_taskbar_context_settings_are_atomic_and_never_delegate_to_explorer() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for token in [
            "taskbar_context: Rc::new",
            "TaskbarContextView::new",
            "TaskbarSettingsView::new",
            "effect.apply_to(&mut updated)?",
            "save_store.borrow_mut().save",
            "taskbar:settings-saved",
            "launch_task_manager()",
            "TaskbarContextCommand::ToggleLockTaskbar",
            "TaskbarContextCommand::ReturnToDefaultExplorer",
            "recover_explorer_shell()",
            "explorer-return:verified",
            "taskbar:lock-toggled",
            "set_owned_taskbar_dock",
            "attach_resize_observer",
            "taskbar_physical_geometry",
            "taskbar:resize-appbar-synced",
            "taskbar:appbar-unavailable-owned-shell",
            "taskbar:resize-owned-workarea-synced",
        ] {
            assert!(production.contains(token), "missing {token}");
        }
        assert!(!production.contains("ms-settings:taskbar"));
        assert!(!production.contains("Shell_TrayWnd"));
        for forbidden in [
            "explorer.exe",
            "StartMenuExperienceHost",
            "SearchHost",
            "ShellExperienceHost",
        ] {
            assert!(!production.contains(forbidden));
        }
        assert!(include_str!("../../taskbar-ui/src/view.rs").contains("cx.stop_propagation();"));
    }

    #[test]
    fn disabled_visible_auto_hide_skips_reconciliation_until_a_transition() {
        use std::{cell::RefCell, rc::Rc, sync::atomic::Ordering};
        use taskbar_ui::AutoHideState;

        let runtime = super::TaskbarAutoHideRuntime {
            monitor: Default::default(),
            state: Rc::new(RefCell::new(AutoHideState::Visible)),
            enabled: Default::default(),
            visibility_hold: Rc::new(|| false),
            fast_hidden: Default::default(),
            fast_enabled: Default::default(),
            fast_rows: Default::default(),
            top_edge: Default::default(),
            stop_reveal_worker: Default::default(),
            reveal_worker: Default::default(),
            restore_appbar: Default::default(),
        };
        assert!(!runtime.needs_reconciliation(false));
        assert!(runtime.needs_reconciliation(true));
        *runtime.enabled.borrow_mut() = true;
        assert!(runtime.needs_reconciliation(false));
        *runtime.enabled.borrow_mut() = false;
        *runtime.state.borrow_mut() = AutoHideState::Hidden;
        assert!(runtime.needs_reconciliation(false));
        *runtime.state.borrow_mut() = AutoHideState::HidePending { deadline_ms: 10 };
        assert!(runtime.needs_reconciliation(false));
        *runtime.state.borrow_mut() = AutoHideState::Visible;
        runtime.fast_enabled.store(true, Ordering::Release);
        assert!(runtime.needs_reconciliation(false));
        runtime.fast_enabled.store(false, Ordering::Release);
        assert!(!runtime.needs_reconciliation(false));
    }

    #[test]
    fn owned_auto_hide_source_retries_lifecycle_and_observes_preview_attention() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for token in [
            "taskbar-auto-hide",
            "physical_cursor_position()",
            "owned_taskbar_resize_active()",
            "transition_pending",
            "if transition_ok",
            "lease.remove_appbar()",
            "let _ = lease.remove_appbar();",
            "window.on_window_should_close",
            "taskbar:auto-hide-close-visible",
            "taskbar:preview-shell-hook-owned",
            "taskbar:auto-hide-teardown-visible",
            "superdesktop-auto-hide-reveal",
            "std::thread::park()",
            "std::thread::park_timeout(Duration::from_millis(50))",
        ] {
            assert!(production.contains(token), "missing {token}");
        }
        assert!(!production.contains("Shell_TrayWnd"));
        assert!(!production.contains("StartMenuExperienceHost"));
    }

    #[test]
    fn task_preview_open_source_keeps_hover_passive_and_click_keyboard_focused() {
        assert!(!super::PreviewOpenSource::Hover.activates_window());
        assert!(!super::PreviewOpenSource::Hover.assigns_keyboard_focus());
        assert!(super::PreviewOpenSource::Click.activates_window());
        assert!(super::PreviewOpenSource::Click.assigns_keyboard_focus());

        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(production.contains("PreviewOpenSource::Hover"));
        assert!(production.contains("PreviewOpenSource::Click"));
        assert!(production.contains("if source.activates_window()"));
        assert!(production.contains("source.assigns_keyboard_focus()"));
        assert!(production.contains("promote_owned_popup_topmost(destination_hwnd)"));
        assert!(production.contains("task-preview:topmost-established"));
        assert!(production.contains("task-preview:topmost-rejected"));
        assert!(production.contains("if topmost_established.get()"));
        assert!(!production.contains("Shell_TrayWnd"));
        assert!(!production.contains("explorer.exe"));

        let view = include_str!("../../taskbar-ui/src/advanced.rs");
        assert!(view.contains("if self.keyboard_focus"));
        assert!(view.contains("window.focus(&self.focus, cx)"));
    }

    #[test]
    fn window_steps_wrap_around_and_never_reselect_the_current_window() {
        let order = [1, 2, 3];
        assert_eq!(super::step_window(&order, Some(1), true), Some(2));
        assert_eq!(super::step_window(&order, Some(3), true), Some(1));
        assert_eq!(super::step_window(&order, Some(1), false), Some(3));
        assert_eq!(super::step_window(&order, None, true), Some(1));
        assert_eq!(super::step_window(&order, Some(9), false), Some(3));
        assert_eq!(super::step_window(&[1], Some(1), true), None);
        assert_eq!(super::step_window(&[], Some(1), true), None);
        assert_eq!(super::step_window(&[], None, false), None);
    }

    #[test]
    fn alt_tab_uses_the_latest_primary_display_and_its_work_area() {
        use super::{alt_tab_options, primary_taskbar_monitor};

        let bounds = ScreenRect { left: 0, top: 0, right: 1920, bottom: 1080 };
        let first = MonitorRecord {
            device_name: "original".into(),
            primary: true,
            bounds: bounds.clone(),
            work_area: bounds,
            dpi_x: 96,
            dpi_y: 96,
        };
        let replacement_bounds = ScreenRect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let second = MonitorRecord {
            device_name: "replacement".into(),
            primary: true,
            bounds: replacement_bounds.clone(),
            work_area: replacement_bounds,
            dpi_x: 144,
            dpi_y: 144,
        };
        assert_eq!(primary_taskbar_monitor(std::slice::from_ref(&first)), Some(&first));
        let mut old_secondary = first;
        old_secondary.primary = false;
        let monitors = [old_secondary, second.clone()];
        let selected = primary_taskbar_monitor(&monitors).unwrap();
        assert_eq!(selected, &second);
        let Some(WindowBounds::Windowed(rect)) = alt_tab_options(selected, 4).window_bounds else {
            panic!("expected a bounded Alt+Tab window");
        };
        assert!(rect.origin.x >= px(-1920.0 / 1.5));
        assert!(rect.origin.x + rect.size.width <= px(0.0));
        assert!(primary_taskbar_monitor(&[]).is_none());
    }

    #[test]
    fn alt_tab_uses_owned_snapshot_dwm_previews_and_exact_foreground_action() {
        let source = include_str!("surface_runtime.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "fn alt_tab_cards()",
            "enumerate_task_windows().unwrap_or_default()",
            "apply_switchable_window_action(window_id.as_str(), action)",
            "AltTabView::new(",
            "ShellHotkeyAction::AltTabForward",
            "ShellHotkeyAction::AltTabCommit",
            "apply_flyout_action(action)",
            "promote_owned_popup_topmost(destination_hwnd)",
        ] {
            assert!(
                production.contains(required),
                "missing Alt+Tab route: {required}"
            );
        }
    }

    #[test]
    fn alt_tab_orders_foreground_first_and_admits_only_switchable_application_windows() {
        let window = |id| super::OwnedTaskWindow {
            hwnd_identity: id,
            process_id: 2,
            window_identity: format!("win:2:{id:X}"),
            application_identity: "fixture.exe".into(),
            title: format!("Window {id}"),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: false,
            foreground: false,
        };
        let candidates = super::alt_tab_windows(vec![
            window(5),
            super::OwnedTaskWindow { tool_window: true, ..window(1) },
            super::OwnedTaskWindow { visible: false, ..window(2) },
            super::OwnedTaskWindow { cloaked: true, ..window(3) },
            super::OwnedTaskWindow { owned_transient: true, ..window(4) },
            super::OwnedTaskWindow { foreground: true, ..window(6) },
            super::OwnedTaskWindow { visible: false, minimized: true, ..window(7) },
            super::OwnedTaskWindow { process_id: 99, ..window(8) },
        ], 99);
        let ids = candidates.iter().map(|window| window.hwnd_identity).collect::<Vec<_>>();
        assert_eq!(ids, vec![6, 5, 7]);
        assert!(candidates[0].foreground);
        assert!(candidates[2].minimized);
    }

    #[test]
    fn task_preview_geometry_anchors_clamps_and_scales_once() {
        for dpi in [96, 144, 168, 216] {
            let monitor = MonitorRecord {
                device_name: format!("dpi-{dpi}"),
                primary: false,
                bounds: ScreenRect {
                    left: -2560,
                    top: -200,
                    right: 0,
                    bottom: 1440,
                },
                work_area: ScreenRect {
                    left: -2560,
                    top: -200,
                    right: 0,
                    bottom: 1380,
                },
                dpi_x: dpi,
                dpi_y: dpi,
            };
            let scale = dpi as f32 / 96.0;
            let work_left = -2560.0 / scale;
            let work_right = 0.0;
            let work_top = -200.0 / scale;
            let explorer_taskbar_bottom = 1380.0 / scale;

            for cards in 1..=4 {
                let interior_anchor = -1280;
                let widths = vec![220; cards];
                let geometry =
                    super::task_flyout_geometry(&monitor, &widths, Some(interior_anchor), false, 1);
                assert!(geometry.left >= work_left + 8.0);
                assert!(geometry.left + geometry.width <= work_right - 8.0 + 0.01);
                assert!(geometry.top >= work_top + 8.0);
                let superdesktop_taskbar_top = explorer_taskbar_bottom - 40.0;
                assert!(
                    geometry.top + geometry.height
                        <= superdesktop_taskbar_top - WindowsGuiMetrics::POPUP_GAP + 0.01
                );
                let anchor_logical = interior_anchor as f32 / scale;
                assert!((geometry.left + geometry.width / 2.0 - anchor_logical).abs() < 0.01);

                let left = super::task_flyout_geometry(&monitor, &widths, Some(-2559), false, 1);
                assert!((left.left - (work_left + 8.0)).abs() < 0.01);
                let right = super::task_flyout_geometry(&monitor, &widths, Some(-1), false, 1);
                assert!((right.left + right.width - (work_right - 8.0)).abs() < 0.01);

                let fallback = super::task_flyout_geometry(&monitor, &widths, None, false, 1);
                assert!((fallback.left + fallback.width / 2.0 - (work_left / 2.0)).abs() < 0.01);
            }
        }

        let compact = MonitorRecord {
            device_name: "compact".into(),
            primary: true,
            bounds: ScreenRect {
                left: 0,
                top: 0,
                right: 200,
                bottom: 120,
            },
            work_area: ScreenRect {
                left: 0,
                top: 0,
                right: 200,
                bottom: 120,
            },
            dpi_x: 96,
            dpi_y: 96,
        };
        let geometry = super::task_flyout_geometry(&compact, &[220; 4], Some(100), false, 1);
        assert_eq!(
            (geometry.left, geometry.top, geometry.width, geometry.height),
            (8.0, 8.0, 184.0, 64.0)
        );
    }

    #[test]
    fn task_preview_clearance_reserves_owned_and_preview_mode_rows() {
        let monitor = MonitorRecord {
            device_name: "negative-mixed-dpi".into(),
            primary: false,
            bounds: ScreenRect {
                left: -3840,
                top: -160,
                right: 0,
                bottom: 2000,
            },
            work_area: ScreenRect {
                left: -3840,
                top: -160,
                right: 0,
                bottom: 1920,
            },
            dpi_x: 144,
            dpi_y: 144,
        };
        let scale = 1.5;
        for owned_shell in [false, true] {
            for rows in 1..=3 {
                let geometry = super::task_flyout_geometry(
                    &monitor,
                    &[320, 280],
                    Some(-1200),
                    owned_shell,
                    rows,
                );
                let taskbar_bottom = if owned_shell {
                    monitor.bounds.bottom
                } else {
                    monitor.work_area.bottom
                } as f32
                    / scale;
                let taskbar_top = taskbar_bottom - WindowsGuiMetrics::taskbar_height(rows);
                assert!(
                    geometry.top + geometry.height
                        <= taskbar_top - WindowsGuiMetrics::POPUP_GAP + 0.01,
                    "mode={owned_shell} rows={rows} geometry={geometry:?} taskbar_top={taskbar_top}"
                );
                assert!(geometry.left >= monitor.bounds.left as f32 / scale);
                assert!(geometry.left + geometry.width <= monitor.bounds.right as f32 / scale);
            }
        }
    }

    #[test]
    fn task_preview_card_width_tracks_live_window_aspect_and_available_width() {
        assert_eq!(super::preview_card_width_for_size(1920, 1080, 420.0), 350);
        assert_eq!(super::preview_card_width_for_size(2560, 1080, 420.0), 420);
        assert_eq!(super::preview_card_width_for_size(1080, 1920, 420.0), 160);
        assert_eq!(super::preview_card_width_for_size(1920, 1080, 264.0), 264);
        assert_eq!(super::preview_card_width_for_size(0, 1080, 420.0), 1);
    }

    #[test]
    fn desktop_transfer_wakes_on_completion_and_when_a_busy_request_is_rejected() {
        use platform_win::common::desktop_operations::CollisionPolicy;
        use shell_core::CorrelationId;
        use std::{
            fs,
            sync::atomic::Ordering,
            time::{Duration, Instant},
        };
        use super::{
            DesktopOperation, DesktopOperationRequest, DesktopOperationTerminal,
            ProductionTransferRuntime, TransferIntent,
        };

        let root = std::env::temp_dir()
            .join(format!("superdesktop-transfer-wake-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let source = root.join("來源.txt");
        let destination = root.join("複製.txt");
        fs::write(&source, b"isolated transfer").unwrap();

        let (runtime, changes) = ProductionTransferRuntime::channel();
        assert!(changes.is_empty());
        let request = DesktopOperationRequest {
            correlation_id: CorrelationId(1),
            operation: DesktopOperation::Transfer {
                source: source.clone(),
                destination: destination.clone(),
                intent: TransferIntent::Copy,
                collision: CollisionPolicy::Fail,
            },
        };
        assert!(runtime.start(vec![(request, vec![root.clone()], "Copy".into())]));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut completed = false;
        while Instant::now() < deadline {
            if changes.try_recv().is_ok() {
                let state = runtime.snapshot.lock().unwrap();
                if state.refresh_pending {
                    assert!(state.status.is_none());
                    assert!(state.active_correlations.is_empty());
                    assert_eq!(
                        state.terminals.as_slice(),
                        [(CorrelationId(1), DesktopOperationTerminal::Succeeded)]
                    );
                    completed = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(completed, "the completed transfer did not wake the consumer");
        assert_eq!(fs::read(&destination).unwrap(), b"isolated transfer");
        fs::remove_file(&destination).unwrap();
        fs::remove_file(&source).unwrap();
        fs::remove_dir(&root).unwrap();

        let (busy, changes) = ProductionTransferRuntime::channel();
        busy.active.store(true, Ordering::Release);
        let request = DesktopOperationRequest {
            correlation_id: CorrelationId(2),
            operation: DesktopOperation::Refresh,
        };
        assert!(!busy.start(vec![(request, Vec::new(), "Busy".into())]));
        assert!(changes.try_recv().is_ok());
        assert!(changes.is_empty());
        assert_eq!(
            busy.snapshot.lock().unwrap().terminals.as_slice(),
            [(CorrelationId(2), DesktopOperationTerminal::Failed)]
        );
    }
}
