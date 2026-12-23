//! Taskbar progress and attention provider. Windows implements the
//! `ITaskbarList4` class object; Linux listens for Unity LauncherEntry
//! updates (`linux.rs`).

#[cfg(windows)]
mod badges;
#[cfg(windows)]
mod explorer_hook;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod overlay;

#[cfg(target_os = "linux")]
fn main() {
    if linux::run().is_err() {
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn main() {
    windows_host::main()
}

#[cfg(windows)]
mod windows_host {
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    io::{self, BufRead, Write},
    sync::{Arc, Mutex, mpsc},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    badges::{BadgeDatabase, POLL_INTERVAL, RETRY_INTERVAL, badges_enabled},
    explorer_hook::{ExplorerHook, OBSERVED_OFFSET},
    overlay::{OverlayIcon, monitor_edges, shared_description},
};
use shell_provider_protocol::{
    TaskbarApplicationBadge, TaskbarAttentionState, TaskbarProgressKind, TaskbarProgressState, TaskbarStateHostRequest,
    TaskbarStateHostResponse, TaskbarStateSnapshot, TaskbarWindowIdentity, TaskbarWindowState,
};
use windows::{
    Win32::{
        Foundation::{
            CLASS_E_NOAGGREGATION, E_FAIL, E_INVALIDARG, HWND, LPARAM, LRESULT, RECT, WPARAM,
        },
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoInitializeEx, CoRegisterClassObject,
                CoRevokeClassObject, IClassFactory, IClassFactory_Impl, REGCLS_MULTIPLEUSE,
            },
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::{
            Controls::HIMAGELIST,
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Shell::{
                ITaskbarList_Impl, ITaskbarList2_Impl, ITaskbarList3_Impl, ITaskbarList4,
                ITaskbarList4_Impl, STPFLAG, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS,
                TBPF_NORMAL, TBPF_PAUSED, TBPFLAG, THUMBBUTTON,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, GetMessageW,
                GetPropW, GetWindowThreadProcessId, HICON, IsWindow, MSG, RegisterClassW,
                RegisterWindowMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, PostThreadMessageW, SetTimer, WM_DISPLAYCHANGE, WM_DPICHANGED,
                WM_QUIT, WM_TIMER,
                WM_SETTINGCHANGE, WM_USER, WNDCLASSW,
                WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{BOOL, Error, GUID, IUnknown, Interface, PCWSTR, Ref, Result, implement, w},
};

const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
}

#[derive(Default)]
struct HostState {
    host_generation: u64,
    snapshot_generation: u64,
    next_observation_generation: u64,
    windows: BTreeMap<(isize, u32), TaskbarWindowState>,
    subscriber: Option<mpsc::SyncSender<()>>,
    overlays: BTreeMap<(isize, u32), OverlayIcon>,
    overlay_edges: BTreeSet<u32>,
    next_overlay_sequence: u64,
    badges: Vec<TaskbarApplicationBadge>,
    badges_hidden: bool,
}

impl HostState {
    fn new() -> Self {
        let generation = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |value| value.as_nanos().min(u128::from(u64::MAX)) as u64)
            .max(1);
        Self {
            host_generation: generation,
            snapshot_generation: 1,
            next_observation_generation: 1,
            windows: BTreeMap::new(),
            subscriber: None,
            overlays: BTreeMap::new(),
            overlay_edges: monitor_edges(),
            next_overlay_sequence: 1,
            badges: Vec::new(),
            badges_hidden: false,
        }
    }

    fn window_mut(&mut self, hwnd: HWND) -> Result<&mut TaskbarWindowState> {
        let (process_id, session_id) = validate_window(hwnd)?;
        let key = (hwnd.0 as isize, process_id);
        if !self.windows.contains_key(&key) {
            let observation_generation = self.next_observation_generation;
            self.next_observation_generation = self
                .next_observation_generation
                .checked_add(1)
                .ok_or_else(|| Error::from(E_FAIL))?;
            self.windows.insert(
                key,
                TaskbarWindowState {
                    identity: TaskbarWindowIdentity {
                        process_id,
                        session_id,
                        hwnd_identity: hwnd.0 as i64,
                        observation_generation,
                    },
                    progress: TaskbarProgressState::none(),
                    attention: TaskbarAttentionState::none(),
                    overlay: None,
                },
            );
        }
        self.windows
            .get_mut(&key)
            .ok_or_else(|| Error::from(E_FAIL))
    }

    fn set_progress_value(&mut self, hwnd: HWND, completed: u64, total: u64) -> Result<()> {
        let window = self.window_mut(hwnd)?;
        let kind = match window.progress.kind {
            TaskbarProgressKind::Paused => TaskbarProgressKind::Paused,
            TaskbarProgressKind::Error => TaskbarProgressKind::Error,
            _ => TaskbarProgressKind::Normal,
        };
        let progress = TaskbarProgressState {
            kind,
            completed,
            total,
        };
        if window.progress != progress {
            window.progress = progress;
            self.changed();
        }
        Ok(())
    }

    fn set_progress_state(&mut self, hwnd: HWND, flags: TBPFLAG) -> Result<()> {
        let window = self.window_mut(hwnd)?;
        window.progress = if flags == TBPF_NOPROGRESS {
            TaskbarProgressState::none()
        } else if flags == TBPF_INDETERMINATE {
            TaskbarProgressState {
                kind: TaskbarProgressKind::Indeterminate,
                completed: 0,
                total: 0,
            }
        } else {
            let kind = if flags == TBPF_NORMAL {
                TaskbarProgressKind::Normal
            } else if flags == TBPF_PAUSED {
                TaskbarProgressKind::Paused
            } else if flags == TBPF_ERROR {
                TaskbarProgressKind::Error
            } else {
                return Err(Error::from(E_INVALIDARG));
            };
            let (completed, total) = if window.progress.total == 0 {
                (0, 1)
            } else {
                (window.progress.completed, window.progress.total)
            };
            TaskbarProgressState {
                kind,
                completed,
                total,
            }
        };
        self.changed();
        Ok(())
    }

    fn set_overlay(&mut self, hwnd: HWND, icon: HICON, description: String) -> Result<()> {
        let window = self.window_mut(hwnd)?;
        let key = (hwnd.0 as isize, window.identity.process_id);
        if icon.is_invalid() {
            let shown = window.overlay.take().is_some();
            if self.overlays.remove(&key).is_some() || shown {
                self.changed();
            }
            return Ok(());
        }
        let sequence = self.next_overlay_sequence;
        self.next_overlay_sequence += 1;
        let overlay = OverlayIcon::copy(icon, description, sequence)
            .ok_or_else(|| Error::from(E_INVALIDARG))?;
        let rendered = overlay.render(&self.overlay_edges);
        self.overlays.insert(key, overlay);
        self.window_mut(hwnd)?.overlay = rendered;
        self.changed();
        Ok(())
    }

    /// The description arrives after its icon.
    fn describe_overlay(&mut self, hwnd: HWND, handle: isize) -> Result<()> {
        let (process_id, _) = validate_window(hwnd)?;
        let key = (hwnd.0 as isize, process_id);
        let Some(overlay) = self.overlays.get_mut(&key) else {
            return Ok(());
        };
        let description = shared_description(handle, process_id);
        if overlay.description != description {
            overlay.description.clone_from(&description);
            if let Some(shown) = self.windows.get_mut(&key).and_then(|window| window.overlay.as_mut())
            {
                shown.description = description;
            }
            self.changed();
        }
        Ok(())
    }

    fn displays_changed(&mut self) {
        let edges = monitor_edges();
        if edges == self.overlay_edges {
            return;
        }
        self.overlay_edges = edges;
        for (key, overlay) in &self.overlays {
            if let Some(window) = self.windows.get_mut(key) {
                window.overlay = overlay.render(&self.overlay_edges);
            }
        }
        if !self.overlays.is_empty() {
            self.changed();
        }
    }

    fn set_badges(&mut self, badges: Vec<TaskbarApplicationBadge>) {
        if self.badges != badges {
            self.badges = badges;
            self.changed();
        }
    }

    fn set_badges_hidden(&mut self, hidden: bool) {
        if self.badges_hidden != hidden {
            self.badges_hidden = hidden;
            self.changed();
        }
    }

    /// Applications do not remove their state before they close a window.
    fn discard_closed_windows(&mut self) {
        self.windows
            .retain(|(hwnd, process_id), _| window_process(HWND(*hwnd as *mut c_void)) == Some(*process_id));
        let windows = &self.windows;
        self.overlays.retain(|key, _| windows.contains_key(key));
    }

    fn changed(&mut self) {
        self.snapshot_generation = self.snapshot_generation.saturating_add(1).max(1);
        if let Some(subscriber) = &self.subscriber {
            let _ = subscriber.try_send(());
        }
    }

    fn snapshot(&mut self) -> TaskbarStateSnapshot {
        self.discard_closed_windows();
        let mut windows = self.windows.values().cloned().collect::<Vec<_>>();
        if self.badges_hidden {
            for window in &mut windows {
                window.overlay = None;
            }
        }
        TaskbarStateSnapshot {
            host_generation: self.host_generation,
            snapshot_generation: self.snapshot_generation,
            windows,
            badges: if self.badges_hidden {
                Vec::new()
            } else {
                self.badges.clone()
            },
            overflowed: false,
        }
    }
}

fn window_process(hwnd: HWND) -> Option<u32> {
    let mut process_id = 0;
    // SAFETY: read-only query that accepts stale window handles.
    (unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) } != 0 && process_id != 0)
        .then_some(process_id)
}

fn validate_window(hwnd: HWND) -> Result<(u32, u32)> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(Error::from(E_INVALIDARG));
    }
    let mut process_id = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) } == 0 || process_id == 0 {
        return Err(Error::from(E_INVALIDARG));
    }
    let mut session_id = 0;
    let mut current_session = 0;
    if unsafe { ProcessIdToSessionId(process_id, &mut session_id) } == 0
        || unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut current_session) } == 0
        || session_id != current_session
    {
        return Err(Error::from(E_INVALIDARG));
    }
    Ok((process_id, session_id))
}

#[implement(ITaskbarList4)]
struct TaskbarListCompat {
    state: Arc<Mutex<HostState>>,
}

impl ITaskbarList_Impl for TaskbarListCompat_Impl {
    fn HrInit(&self) -> Result<()> {
        Ok(())
    }
    fn AddTab(&self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }
    fn DeleteTab(&self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }
    fn ActivateTab(&self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }
    fn SetActiveAlt(&self, _hwnd: HWND) -> Result<()> {
        Ok(())
    }
}

impl ITaskbarList2_Impl for TaskbarListCompat_Impl {
    fn MarkFullscreenWindow(&self, _hwnd: HWND, _fullscreen: BOOL) -> Result<()> {
        Ok(())
    }
}

impl ITaskbarList3_Impl for TaskbarListCompat_Impl {
    fn SetProgressValue(&self, hwnd: HWND, completed: u64, total: u64) -> Result<()> {
        if total == 0 || completed > total {
            return Err(Error::from(E_INVALIDARG));
        }
        self.state
            .lock()
            .map_err(|_| Error::from(E_FAIL))?
            .set_progress_value(hwnd, completed, total)
    }

    fn SetProgressState(&self, hwnd: HWND, flags: TBPFLAG) -> Result<()> {
        self.state
            .lock()
            .map_err(|_| Error::from(E_FAIL))?
            .set_progress_state(hwnd, flags)
    }

    fn RegisterTab(&self, _tab: HWND, _mdi: HWND) -> Result<()> {
        Ok(())
    }
    fn UnregisterTab(&self, _tab: HWND) -> Result<()> {
        Ok(())
    }
    fn SetTabOrder(&self, _tab: HWND, _before: HWND) -> Result<()> {
        Ok(())
    }
    fn SetTabActive(&self, _tab: HWND, _mdi: HWND, _reserved: u32) -> Result<()> {
        Ok(())
    }
    fn ThumbBarAddButtons(
        &self,
        _hwnd: HWND,
        _count: u32,
        _buttons: *const THUMBBUTTON,
    ) -> Result<()> {
        Ok(())
    }
    fn ThumbBarUpdateButtons(
        &self,
        _hwnd: HWND,
        _count: u32,
        _buttons: *const THUMBBUTTON,
    ) -> Result<()> {
        Ok(())
    }
    fn ThumbBarSetImageList(&self, _hwnd: HWND, _images: HIMAGELIST) -> Result<()> {
        Ok(())
    }
    fn SetOverlayIcon(&self, hwnd: HWND, icon: HICON, description: &PCWSTR) -> Result<()> {
        let description = if description.is_null() {
            String::new()
        } else {
            // SAFETY: COM supplies a zero-terminated string for this call.
            unsafe { description.to_string() }.unwrap_or_default()
        };
        self.state
            .lock()
            .map_err(|_| Error::from(E_FAIL))?
            .set_overlay(hwnd, icon, description)
    }
    fn SetThumbnailTooltip(&self, _hwnd: HWND, _tip: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn SetThumbnailClip(&self, _hwnd: HWND, _clip: *const RECT) -> Result<()> {
        Ok(())
    }
}

impl ITaskbarList4_Impl for TaskbarListCompat_Impl {
    fn SetTabProperties(&self, _tab: HWND, _flags: STPFLAG) -> Result<()> {
        Ok(())
    }
}

#[implement(IClassFactory)]
struct TaskbarClassFactory {
    state: Arc<Mutex<HostState>>,
}

impl IClassFactory_Impl for TaskbarClassFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> Result<()> {
        if !outer.is_null() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        if iid.is_null() || output.is_null() {
            return Err(Error::from(E_INVALIDARG));
        }
        let object: ITaskbarList4 = TaskbarListCompat {
            state: Arc::clone(&self.state),
        }
        .into();
        // SAFETY: COM supplied writable output storage and a valid IID pointer.
        unsafe { object.query(iid, output).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// `ITaskbarList` runs inside each application. Its calls arrive as private
/// messages at the window named by the first tray window's `TaskbandHWND`.
const BAND_SET_PROGRESS_VALUE: u32 = WM_USER + 64;
const BAND_SET_PROGRESS_STATE: u32 = WM_USER + 65;
const BAND_SET_OVERLAY_ICON: u32 = WM_USER + 79;
const BAND_SET_OVERLAY_DESCRIPTION: u32 = WM_USER + 85;
const HOOK_CHECK_MS: u32 = 1_000;
const BAND_LAST_MESSAGE: u32 = WM_USER + 127;
/// The in-process object scales completed / total to this range.
const BAND_PROGRESS_TOTAL: u64 = 65_534;

thread_local! {
    static BAND_STATE: std::cell::RefCell<Option<Arc<Mutex<HostState>>>> =
        const { std::cell::RefCell::new(None) };
    /// The message that is being passed on to Explorer.
    static FORWARDED: std::cell::Cell<Option<(u32, usize, isize)>> =
        const { std::cell::Cell::new(None) };
    static SHELL_HOOK_MESSAGE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn explorer_task_band() -> Option<HWND> {
    let mut previous = None;
    for _ in 0..16 {
        // SAFETY: static class name; the previous HWND is only an enumeration cursor.
        let tray = unsafe {
            FindWindowExW(None, previous, w!("Shell_TrayWnd"), PCWSTR::null())
        }
        .ok()
        .filter(|tray| !tray.0.is_null())?;
        // SAFETY: read-only property queries.
        unsafe {
            if GetPropW(tray, w!("SuperDesktop.TrayHost")).is_invalid() {
                let band = GetPropW(tray, w!("TaskbandHWND"));
                return (!band.is_invalid()).then_some(HWND(band.0));
            }
        }
        previous = Some(tray);
    }
    None
}

fn apply_band_message(state: &mut HostState, message: u32, wparam: WPARAM, lparam: LPARAM) {
    let hwnd = HWND(wparam.0 as *mut c_void);
    let _ = match message {
        BAND_SET_PROGRESS_VALUE => state.set_progress_value(
            hwnd,
            (lparam.0 as u32 as u64).min(BAND_PROGRESS_TOTAL),
            BAND_PROGRESS_TOTAL,
        ),
        BAND_SET_PROGRESS_STATE => state.set_progress_state(hwnd, TBPFLAG(lparam.0 as i32)),
        BAND_SET_OVERLAY_ICON => {
            state.set_overlay(hwnd, HICON(lparam.0 as *mut c_void), String::new())
        }
        BAND_SET_OVERLAY_DESCRIPTION => state.describe_overlay(hwnd, lparam.0),
        _ => Ok(()),
    };
}

fn apply_to_state(message: u32, wparam: WPARAM, lparam: LPARAM) {
    BAND_STATE.with(|slot| {
        if let Some(state) = slot.borrow().as_ref()
            && let Ok(mut state) = state.lock()
        {
            apply_band_message(&mut state, message, wparam, lparam);
        }
    });
}

unsafe extern "system" fn task_band_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(message, WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE) {
        let _ = std::panic::catch_unwind(|| {
            BAND_STATE.with(|slot| {
                if let Some(state) = slot.borrow().as_ref()
                    && let Ok(mut state) = state.lock()
                {
                    state.displays_changed();
                }
            });
        });
    }
    let observed = message.wrapping_sub(OBSERVED_OFFSET);
    if (WM_USER..=BAND_LAST_MESSAGE).contains(&observed) {
        // Explorer received this message from an application. Skip the one that
        // this window passed on itself.
        if FORWARDED.get() != Some((observed, wparam.0, lparam.0)) {
            let _ = std::panic::catch_unwind(|| apply_to_state(observed, wparam, lparam));
        }
        return LRESULT(0);
    }
    if !(WM_USER..=BAND_LAST_MESSAGE).contains(&message) && message != SHELL_HOOK_MESSAGE.get() {
        // SAFETY: forwards the original message unchanged.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    std::panic::catch_unwind(|| {
        apply_to_state(message, wparam, lparam);
        // Explorer keeps receiving the same updates for its own hidden taskbar.
        let mut result = 0;
        if let Some(band) = explorer_task_band() {
            // SAFETY: these private messages carry only scalar values and handles.
            FORWARDED.set(Some((message, wparam.0, lparam.0)));
            unsafe {
                SendMessageTimeoutW(
                    band,
                    message,
                    wparam,
                    lparam,
                    SMTO_ABORTIFHUNG,
                    1_000,
                    Some(&mut result),
                );
            }
            FORWARDED.set(None);
        }
        LRESULT(result as isize)
    })
    .unwrap_or(LRESULT(0))
}

/// Ends when the returned thread receives `WM_QUIT`.
fn start_task_band(state: Arc<Mutex<HostState>>) -> Option<TaskBand> {
    let (ready, thread_id) = mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("superdesktop-task-band".into())
        .spawn(move || {
            BAND_STATE.set(Some(state));
            // SAFETY: read-only identity of this thread.
            let _ = ready.send(unsafe { GetCurrentThreadId() });
            // The window announces this host to applications, so the hook must
            // already repeat what they send to Explorer.
            let mut hook = ExplorerHook::default();
            hook.follow(explorer_task_band());
            let class = WNDCLASSW {
                lpfnWndProc: Some(task_band_proc),
                lpszClassName: w!("SuperDesktop.TaskBand"),
                ..WNDCLASSW::default()
            };
            // SAFETY: static names and procedure; the window belongs to this thread.
            unsafe {
                SHELL_HOOK_MESSAGE.set(RegisterWindowMessageW(w!("SHELLHOOK")));
                if RegisterClassW(&class) == 0
                    || CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        class.lpszClassName,
                        PCWSTR::null(),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        None,
                        None,
                    )
                    .is_err()
                {
                    return;
                }
                SetTimer(None, 0, HOOK_CHECK_MS, None);
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    if message.message == WM_TIMER && message.hwnd.is_invalid() {
                        hook.follow(explorer_task_band());
                    }
                    DispatchMessageW(&message);
                }
            }
        })
        .ok()?;
    Some(TaskBand {
        thread_id: thread_id.recv().ok()?,
        thread: Some(thread),
    })
}

struct TaskBand {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for TaskBand {
    fn drop(&mut self) {
        // SAFETY: posts to the thread owned by this value.
        let posted =
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok();
        if let Some(thread) = self.thread.take().filter(|_| posted) {
            let _ = thread.join();
        }
    }
}

/// Follows the badges of packaged applications until the process exits.
fn start_badges(state: Arc<Mutex<HostState>>) {
    let _ = std::thread::Builder::new()
        .name("superdesktop-badges".into())
        .spawn(move || {
            let mut database = None;
            loop {
                let hidden = !badges_enabled();
                let update = match database.as_mut().map(BadgeDatabase::poll) {
                    Some(Ok(update)) => update,
                    Some(Err(())) => {
                        database = None;
                        std::thread::sleep(RETRY_INTERVAL);
                        None
                    }
                    None => None,
                };
                {
                    let Ok(mut state) = state.lock() else { return };
                    state.set_badges_hidden(hidden);
                    if let Some(badges) = update {
                        state.set_badges(badges);
                    }
                }
                if database.is_none() {
                    database = BadgeDatabase::open();
                    if database.is_none() {
                        std::thread::sleep(RETRY_INTERVAL);
                    }
                    continue;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        });
}

fn write_response(output: &mut impl Write, response: &TaskbarStateHostResponse) -> io::Result<()> {
    serde_json::to_writer(&mut *output, response)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn stream_snapshots(state: Arc<Mutex<HostState>>, input: impl BufRead) -> Result<()> {
    let (dirty, updates) = mpsc::sync_channel(1);
    {
        let mut state = state.lock().map_err(|_| Error::from(E_FAIL))?;
        let _ = dirty.try_send(());
        state.subscriber = Some(dirty);
    }
    let write_state = Arc::clone(&state);
    let writer = std::thread::spawn(move || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let mut sent_generation = 0;
        for () in updates {
            let snapshot = {
                let mut state = write_state
                    .lock()
                    .map_err(|_| io::Error::other("taskbar state poisoned"))?;
                if sent_generation == state.snapshot_generation {
                    continue;
                }
                state.snapshot()
            };
            sent_generation = snapshot.snapshot_generation;
            write_response(&mut stdout, &TaskbarStateHostResponse::Snapshot(snapshot))?;
        }
        write_response(&mut stdout, &TaskbarStateHostResponse::Shutdown)
    });
    for line in input.lines() {
        match line {
            Ok(line)
                if matches!(
                    serde_json::from_str(&line),
                    Ok(TaskbarStateHostRequest::Shutdown)
                ) =>
            {
                break;
            }
            Err(_) => break,
            _ => {}
        }
    }
    state
        .lock()
        .map_err(|_| Error::from(E_FAIL))?
        .subscriber
        .take();
    writer
        .join()
        .map_err(|_| Error::from(E_FAIL))?
        .map_err(|_| Error::from(E_FAIL))
}

fn run() -> Result<()> {
    // SAFETY: initializes COM once for this process before creating COM objects.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    // Without it Windows reports scaled display sizes to this process.
    // SAFETY: called before any window or display query of this process.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let state = Arc::new(Mutex::new(HostState::new()));
    let _task_band = start_task_band(Arc::clone(&state));
    start_badges(Arc::clone(&state));
    let factory: IClassFactory = TaskbarClassFactory {
        state: Arc::clone(&state),
    }
    .into();
    // SAFETY: factory remains alive until the cookie is explicitly revoked.
    let cookie = unsafe {
        CoRegisterClassObject(
            &CLSID_TASKBAR_LIST,
            &factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?
    };
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let result = loop {
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) => break Ok(()),
            Err(_) => break Err(Error::from(E_FAIL)),
            Ok(_) => {}
        }
        let response = match serde_json::from_str::<TaskbarStateHostRequest>(&line).ok() {
            Some(TaskbarStateHostRequest::Subscribe) => {
                break stream_snapshots(Arc::clone(&state), input);
            }
            Some(TaskbarStateHostRequest::Snapshot) => state
                .lock()
                .map(|mut state| TaskbarStateHostResponse::Snapshot(state.snapshot()))
                .unwrap_or(TaskbarStateHostResponse::InvalidRequest),
            Some(TaskbarStateHostRequest::Health) => state
                .lock()
                .map(|state| TaskbarStateHostResponse::Health {
                    host_generation: state.host_generation,
                    provider_available: true,
                })
                .unwrap_or(TaskbarStateHostResponse::InvalidRequest),
            Some(TaskbarStateHostRequest::Shutdown) => {
                break write_response(
                    &mut io::stdout().lock(),
                    &TaskbarStateHostResponse::Shutdown,
                )
                .map_err(|_| Error::from(E_FAIL));
            }
            None => TaskbarStateHostResponse::InvalidRequest,
        };
        if write_response(&mut io::stdout().lock(), &response).is_err() {
            break Err(Error::from(E_FAIL));
        }
    };
    // SAFETY: revokes exactly the successful registration owned above.
    unsafe { CoRevokeClassObject(cookie) }?;
    result
}

pub(super) fn main() {
    if run().is_err() {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_band_messages_update_progress_for_a_live_window() {
        // SAFETY: read-only query of the current desktop window list.
        let window = unsafe { FindWindowExW(None, None, PCWSTR::null(), PCWSTR::null()) };
        let Ok(window) = window else { return };
        if validate_window(window).is_err() {
            return;
        }
        let mut state = HostState::new();
        let target = WPARAM(window.0 as usize);
        apply_band_message(&mut state, BAND_SET_PROGRESS_VALUE, target, LPARAM(32_767));
        let progress = state.snapshot().windows[0].progress.clone();
        assert_eq!(progress.kind, TaskbarProgressKind::Normal);
        assert_eq!((progress.completed, progress.total), (32_767, BAND_PROGRESS_TOTAL));
        apply_band_message(
            &mut state,
            BAND_SET_PROGRESS_STATE,
            target,
            LPARAM(TBPF_ERROR.0 as isize),
        );
        assert_eq!(state.snapshot().windows[0].progress.kind, TaskbarProgressKind::Error);
        apply_band_message(&mut state, BAND_SET_PROGRESS_STATE, target, LPARAM(0));
        assert_eq!(state.snapshot().windows[0].progress, TaskbarProgressState::none());
        apply_band_message(&mut state, BAND_SET_PROGRESS_VALUE, WPARAM(0), LPARAM(1));
        assert_eq!(state.snapshot().windows.len(), 1);
    }

    #[test]
    fn task_band_messages_set_replace_and_clear_the_overlay() {
        use windows::Win32::UI::WindowsAndMessaging::{IDI_ERROR, IDI_INFORMATION, LoadIconW};
        // SAFETY: read-only query of the current desktop window list.
        let window = unsafe { FindWindowExW(None, None, PCWSTR::null(), PCWSTR::null()) };
        let Ok(window) = window else { return };
        if validate_window(window).is_err() {
            return;
        }
        // SAFETY: shared system icons.
        let (first, second) = unsafe {
            (LoadIconW(None, IDI_ERROR).unwrap(), LoadIconW(None, IDI_INFORMATION).unwrap())
        };
        let mut state = HostState::new();
        let target = WPARAM(window.0 as usize);
        let set = |state: &mut HostState, icon: isize| {
            apply_band_message(state, BAND_SET_OVERLAY_ICON, target, LPARAM(icon));
            state.snapshot().windows[0].overlay.clone()
        };
        let first = set(&mut state, first.0 as isize).unwrap();
        let second = set(&mut state, second.0 as isize).unwrap();
        assert!(second.sequence > first.sequence);
        assert_ne!(first.images, second.images);
        assert_eq!(second.images.len(), state.overlay_edges.len());
        state.set_badges_hidden(true);
        assert_eq!(state.snapshot().windows[0].overlay, None);
        state.set_badges_hidden(false);
        assert_eq!(state.snapshot().windows[0].overlay, Some(second));
        assert_eq!(set(&mut state, 0), None);
        assert!(state.overlays.is_empty());
    }

    #[test]
    fn closed_windows_leave_the_snapshot() {
        let mut state = HostState::new();
        state.windows.insert(
            (1, 1),
            TaskbarWindowState {
                identity: TaskbarWindowIdentity {
                    process_id: 1,
                    session_id: 1,
                    hwnd_identity: 1,
                    observation_generation: 1,
                },
                progress: TaskbarProgressState::none(),
                attention: TaskbarAttentionState::none(),
                overlay: None,
            },
        );
        assert!(state.snapshot().windows.is_empty());
    }

    #[test]
    fn burst_of_mutations_keeps_one_notification_and_latest_generation() {
        let (dirty, updates) = mpsc::sync_channel(1);
        let mut state = HostState::new();
        state.subscriber = Some(dirty);
        for _ in 0..100 {
            state.changed();
        }
        assert_eq!(updates.try_recv(), Ok(()));
        assert_eq!(updates.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(state.snapshot().snapshot_generation, 101);
        state.changed();
        assert_eq!(updates.try_recv(), Ok(()));
    }
}
}
