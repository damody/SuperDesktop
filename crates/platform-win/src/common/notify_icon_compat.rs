//! Bounded, owned ingress for documented `NOTIFYICONDATAW` fields.

// SAFETY: Every Win32 pointer is either an owned allocation installed in this module's window
// userdata slot, a callback payload copied completely before the callback returns, or a handle
// validated for the current process/session before use. Teardown clears userdata before freeing
// it, the worker thread owns its HWND, and no borrowed shell memory escapes this module.

use std::{
    collections::{BTreeSet, VecDeque},
    io::Write,
    mem::{offset_of, size_of},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use shell_provider_protocol::{
    IconData, NotificationEventKind, NotificationSeverity, NotifyIconCallbackRoute, NotifyIconClientIdentity,
    NotifyIconIdentity, NotifyIconLayoutVersion, OwnedNotificationContent, OwnedNotifyIcon,
    Validate,
};
use windows::Win32::{
    Foundation::{
        CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
    },
    System::{
        DataExchange::COPYDATASTRUCT,
        Threading::{
            GetCurrentThreadId, OpenProcess, PROCESS_SYNCHRONIZE,
        },
    },
    UI::{
        Input::KeyboardAndMouse::GetDoubleClickTime,
        Shell::{
            ABE_BOTTOM, ABE_TOP, ABM_GETTASKBARPOS, NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_REALTIME, NIF_SHOWTIP, NIF_STATE,
            NIF_TIP, NOTIFYICONDATAW,
        },
        WindowsAndMessaging::{
            CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
            DispatchMessageW, FindWindowW, GWLP_USERDATA, GetCursorPos, GetMessageW,
            GetWindowLongPtrW, GetWindowThreadProcessId, HWND_BROADCAST, IsWindow, MSG,
            PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
            SetForegroundWindow, SetWindowLongPtrW, TranslateMessage, UnregisterClassW,
            EnumWindows, GW_OWNER, GWL_EXSTYLE, GetPropW, GetWindow, IsWindowVisible,
            SendNotifyMessageW, SetTimer, WM_TIMER, WS_EX_APPWINDOW, HWND_TOPMOST, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
            PostThreadMessageW, QS_ALLINPUT, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSIZE, SendMessageTimeoutW, SetPropW, SetWindowPos, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_CLOSE, WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_LBUTTONDBLCLK,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NULL, WM_RBUTTONDOWN,
            WM_RBUTTONUP, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
};
use windows::core::{BOOL, PCWSTR, w};

const SUPPORTED_FLAGS: u32 = NIF_MESSAGE.0
    | NIF_ICON.0
    | NIF_TIP.0
    | NIF_STATE.0
    | NIF_INFO.0
    | NIF_GUID.0
    | NIF_REALTIME.0
    | NIF_SHOWTIP.0;
const ICON_EDGE: u32 = 32;
const COPYDATA_SIGNATURE: usize = 1;
const MAX_COPYDATA_BYTES: usize = 2_048;
const PACKED_V1_SIZE: u32 = 152;
const PACKED_V2_SIZE: u32 = 936;
const PACKED_V3_SIZE: u32 = 952;
const PACKED_V4_SIZE: u32 = 956;
pub const MAX_NOTIFY_ICON_INGRESS: usize = 512;
const COMPATIBILITY_CLASS: &[u16] = &[
    b'S' as u16,
    b'h' as u16,
    b'e' as u16,
    b'l' as u16,
    b'l' as u16,
    b'_' as u16,
    b'T' as u16,
    b'r' as u16,
    b'a' as u16,
    b'y' as u16,
    b'W' as u16,
    b'n' as u16,
    b'd' as u16,
    0,
];
const TASKBAR_CREATED: &[u16] = &[
    b'T' as u16,
    b'a' as u16,
    b's' as u16,
    b'k' as u16,
    b'b' as u16,
    b'a' as u16,
    b'r' as u16,
    b'C' as u16,
    b'r' as u16,
    b'e' as u16,
    b'a' as u16,
    b't' as u16,
    b'e' as u16,
    b'd' as u16,
    0,
];
const NIN_SELECT: u32 = 0x0400;
const NIN_KEYSELECT: u32 = 0x0401;
const COMPATIBILITY_MARK: PCWSTR = w!("SuperDesktop.TrayHost");
const TASK_BAND_PROPERTY: PCWSTR = w!("TaskbandHWND");
/// Window class of the task band that receives `ITaskbarList` updates.
pub const TASK_BAND_CLASS: PCWSTR = w!("SuperDesktop.TaskBand");
const APPBAR_COPYDATA: usize = 0;
const ICON_RECT_COPYDATA: usize = 3;
const EXPLORER_REPLY_MS: u32 = 1_000;
const EXPLORER_RECHECK_MS: u32 = 1_000;
/// Applications register all their icons right after the announcement, so the
/// window order is checked more often at that time.
const REGISTRATION_RECHECK_MS: u32 = 50;
const REGISTRATION_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);
/// Limits how often applications are asked to register again.
const MAX_REANNOUNCEMENTS: u8 = 3;

/// Volume, network and power icons that Explorer registers for its own taskbar.
/// The owned taskbar already presents the same status.
fn explorer_system_icon(guid: Option<[u8; 16]>) -> bool {
    guid.is_some_and(|guid| {
        matches!(guid[0], 0x73..=0x75)
            && guid[1..]
                == [
                    0xae, 0x20, 0x78, 0xe3, 0x23, 0x29, 0x42, 0x82, 0xc1, 0xe4, 0x1c, 0xb6, 0x7d,
                    0x5b, 0x9c,
                ]
    })
}

#[derive(Clone, Debug)]
pub struct NotifyIconIngress {
    pub message: u32,
    pub input: NotifyIconCopyInput,
}

struct WindowContext {
    queue: Arc<Mutex<NotifyIconIngressQueue>>,
    accepting: Arc<AtomicBool>,
    beside_explorer: bool,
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
                    // A partial update must not discard fields of an earlier one.
                    && existing.input.flags & !event.input.flags == 0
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

pub struct NotifyIconCompatibilityWindow {
    hwnd: isize,
    thread_id: u32,
    accepting: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NotifyIconCompatibilityWindow {
    pub fn start() -> Result<(Self, Arc<Mutex<NotifyIconIngressQueue>>), &'static str> {
        if unsafe { FindWindowW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), PCWSTR::null()) }
            .is_ok_and(|window| !window.0.is_null())
        {
            return Err("notify-icon-shell-tray-window-exists");
        }
        let queue = Arc::new(Mutex::new(NotifyIconIngressQueue::default()));
        let thread_queue = Arc::clone(&queue);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let accepting = Arc::new(AtomicBool::new(true));
        let thread_accepting = Arc::clone(&accepting);
        let thread = thread::spawn(move || {
            run_compatibility_window(thread_queue, thread_accepting, ready_sender);
        });
        let hwnd = ready_receiver
            .recv()
            .map_err(|_| "notify-icon-window-thread")??;
        Ok((
            Self {
                hwnd,
                thread_id: 0,
                accepting,
                thread: Some(thread),
            },
            queue,
        ))
    }

    /// Runs in front of Explorer's own tray window. Requests meant for Explorer
    /// are forwarded, and the window makes room whenever Explorer restarts.
    pub fn start_beside_explorer()
    -> Result<(Self, Arc<Mutex<NotifyIconIngressQueue>>), &'static str> {
        let queue = Arc::new(Mutex::new(NotifyIconIngressQueue::default()));
        let accepting = Arc::new(AtomicBool::new(true));
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let thread = {
            let (queue, accepting) = (Arc::clone(&queue), Arc::clone(&accepting));
            thread::spawn(move || run_beside_explorer(&queue, &accepting, &ready_sender))
        };
        let (hwnd, thread_id) = ready_receiver
            .recv()
            .map_err(|_| "notify-icon-window-thread")??;
        Ok((
            Self {
                hwnd,
                thread_id,
                accepting,
                thread: Some(thread),
            },
            queue,
        ))
    }

    pub fn hwnd_identity(&self) -> isize {
        self.hwnd
    }

    pub fn teardown(&mut self) {
        if !self.accepting.swap(false, Ordering::AcqRel) {
            return;
        }
        if self.thread_id != 0 {
            // The window can be replaced while Explorer restarts, so stop its thread.
            let _ =
                unsafe { PostThreadMessageW(self.thread_id, WM_NULL, WPARAM(0), LPARAM(0)) };
        } else if self.hwnd != 0 {
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.hwnd = 0;
    }
}

impl Drop for NotifyIconCompatibilityWindow {
    fn drop(&mut self) {
        self.teardown();
    }
}

fn run_compatibility_window(
    queue: Arc<Mutex<NotifyIconIngressQueue>>,
    accepting: Arc<AtomicBool>,
    ready: mpsc::SyncSender<Result<isize, &'static str>>,
) {
    let instance = HINSTANCE::default();
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(notify_icon_window_proc),
        hInstance: instance,
        lpszClassName: PCWSTR(COMPATIBILITY_CLASS.as_ptr()),
        ..WNDCLASSW::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        let _ = ready.send(Err("notify-icon-register-class"));
        return;
    }
    let context = Box::new(WindowContext {
        queue,
        accepting,
        beside_explorer: false,
    });
    let context_ptr = Box::into_raw(context);
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(COMPATIBILITY_CLASS.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            Some(context_ptr.cast()),
        )
    } {
        Ok(hwnd) => hwnd,
        Err(_) => {
            unsafe {
                drop(Box::from_raw(context_ptr));
            }
            let _ =
                unsafe { UnregisterClassW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), Some(instance)) };
            let _ = ready.send(Err("notify-icon-create-window"));
            return;
        }
    };
    let raw = hwnd.0 as isize;
    let _ = ready.send(Ok(raw));
    // SAFETY: thread timer of this window; the window removes it on destruction.
    unsafe { SetTimer(Some(hwnd), 1, EXPLORER_RECHECK_MS, None) };
    let mut announcer = TaskButtonAnnouncer::default();
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if message.message == WM_TIMER && message.hwnd == hwnd {
            publish_task_band(hwnd);
            announcer.update(false);
        }
    }
    let _ = unsafe { UnregisterClassW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), Some(instance)) };
}

pub(super) fn is_compatibility_window(hwnd: HWND) -> bool {
    // SAFETY: read-only property query of a live window.
    !unsafe { GetPropW(hwnd, COMPATIBILITY_MARK) }.is_invalid()
}

/// Names the window that receives `ITaskbarList` calls. Applications read it
/// from the first tray window, and `HrInit` fails when it is missing.
fn publish_task_band(hwnd: HWND) {
    let band = unsafe { FindWindowW(TASK_BAND_CLASS, PCWSTR::null()) }
        .ok()
        .filter(|band| !band.0.is_null())
        .map(|band| HANDLE(band.0))
        .or_else(|| {
            super::native_taskbar::explorer_taskbar()
                .map(|explorer| unsafe { GetPropW(explorer, TASK_BAND_PROPERTY) })
                .filter(|band| !band.is_invalid())
        });
    if let Some(band) = band {
        let _ = unsafe { SetPropW(hwnd, TASK_BAND_PROPERTY, Some(band)) };
    }
}

/// Asks applications to send the state of their taskbar buttons again. Windows
/// does the same whenever a taskbar creates a button.
#[derive(Default)]
struct TaskButtonAnnouncer {
    band: isize,
    windows: BTreeSet<isize>,
}

impl TaskButtonAnnouncer {
    /// Returns the windows that need the message now. While Explorer runs, it
    /// announces the buttons of new windows itself.
    fn pending(
        &mut self,
        band: isize,
        windows: BTreeSet<isize>,
        beside_explorer: bool,
    ) -> Vec<isize> {
        if band == 0 {
            return Vec::new();
        }
        let band_changed = std::mem::replace(&mut self.band, band) != band;
        let pending = windows
            .iter()
            .copied()
            .filter(|window| {
                band_changed || (!beside_explorer && !self.windows.contains(window))
            })
            .collect();
        self.windows = windows;
        pending
    }

    fn update(&mut self, beside_explorer: bool) {
        // SAFETY: read-only query with a static class name.
        let band = unsafe { FindWindowW(TASK_BAND_CLASS, PCWSTR::null()) }
            .map_or(0, |band| band.0 as isize);
        if band == 0 || (beside_explorer && band == self.band) {
            return;
        }
        let pending = self.pending(band, task_button_windows(), beside_explorer);
        if pending.is_empty() {
            return;
        }
        // SAFETY: the registered message carries no data, and the call does not
        // wait for the applications.
        unsafe {
            let message = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            for window in pending {
                let _ = SendNotifyMessageW(HWND(window as *mut _), message, WPARAM(0), LPARAM(0));
            }
        }
    }
}

fn task_button_windows() -> BTreeSet<isize> {
    unsafe extern "system" fn collect(hwnd: HWND, windows: LPARAM) -> BOOL {
        // SAFETY: observation-only queries; `windows` is borrowed by the caller.
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.0.is_null());
            if IsWindowVisible(hwnd).as_bool()
                && style & WS_EX_TOOLWINDOW.0 == 0
                && (!owned || style & WS_EX_APPWINDOW.0 != 0)
            {
                (*(windows.0 as *mut BTreeSet<isize>)).insert(hwnd.0 as isize);
            }
        }
        BOOL(1)
    }
    let mut windows = BTreeSet::new();
    // SAFETY: the callback only uses the set during this call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut windows as isize)) };
    windows
}

fn create_beside_explorer(
    queue: &Arc<Mutex<NotifyIconIngressQueue>>,
    accepting: &Arc<AtomicBool>,
) -> Result<HWND, &'static str> {
    let context = Box::into_raw(Box::new(WindowContext {
        queue: Arc::clone(queue),
        accepting: Arc::clone(accepting),
        beside_explorer: true,
    }));
    // SAFETY: the class is registered by this thread, and the window owns the
    // context until WM_DESTROY.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            PCWSTR(COMPATIBILITY_CLASS.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            Some(context.cast()),
        )
        .map_err(|_| {
            drop(Box::from_raw(context));
            "notify-icon-create-window"
        })?;
        let _ = SetPropW(hwnd, COMPATIBILITY_MARK, Some(HANDLE(1 as _)));
        publish_task_band(hwnd);
        Ok(hwnd)
    }
}

struct ExplorerProcess(HANDLE);

impl ExplorerProcess {
    fn open() -> Option<Self> {
        let taskbar = super::native_taskbar::explorer_taskbar()?;
        let mut process_id = 0;
        // SAFETY: synchronize-only handle, closed on drop.
        unsafe {
            GetWindowThreadProcessId(taskbar, Some(&mut process_id));
            OpenProcess(PROCESS_SYNCHRONIZE, false, process_id)
                .ok()
                .map(Self)
        }
    }
}

impl Drop for ExplorerProcess {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn run_beside_explorer(
    queue: &Arc<Mutex<NotifyIconIngressQueue>>,
    accepting: &Arc<AtomicBool>,
    ready: &mpsc::SyncSender<Result<(isize, u32), &'static str>>,
) {
    let class = WNDCLASSW {
        lpfnWndProc: Some(notify_icon_window_proc),
        lpszClassName: PCWSTR(COMPATIBILITY_CLASS.as_ptr()),
        ..WNDCLASSW::default()
    };
    // SAFETY: the static class name and procedure outlive the class.
    if unsafe { RegisterClassW(&class) } == 0 {
        let _ = ready.send(Err("notify-icon-register-class"));
        return;
    }
    let mut window = match create_beside_explorer(queue, accepting) {
        Ok(window) => Some(window),
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut explorer = ExplorerProcess::open();
    let mut explorer_seen = false;
    let _ = ready.send(Ok((
        window.map_or(0, |window| window.0 as isize),
        // SAFETY: read-only current thread identity.
        unsafe { GetCurrentThreadId() },
    )));
    let mut next_check = std::time::Instant::now();
    let mut announcer = TaskButtonAnnouncer::default();
    let mut registration_ends = std::time::Instant::now() + REGISTRATION_PERIOD;
    let mut reannouncements = 0;
    while accepting.load(Ordering::Acquire) {
        let handles = explorer.as_ref().map(|process| process.0);
        // SAFETY: the optional process handle stays owned during the wait, and
        // every message belongs to this thread.
        unsafe {
            let result = MsgWaitForMultipleObjects(
                handles.as_ref().map(std::slice::from_ref),
                false,
                if registration_ends > std::time::Instant::now() {
                    REGISTRATION_RECHECK_MS
                } else {
                    EXPLORER_RECHECK_MS
                },
                QS_ALLINPUT,
            );
            if handles.is_some() && result == WAIT_OBJECT_0 {
                // A starting Explorer becomes the Shell only when it finds no
                // other tray window.
                explorer = None;
                explorer_seen = false;
                if let Some(window) = window.take() {
                    let _ = DestroyWindow(window);
                }
            }
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if let Some(window) = window
            // SAFETY: read-only lookup of the first tray window.
            && unsafe { FindWindowW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), PCWSTR::null()) }
                .is_ok_and(|first| first != window)
        {
            // Icons registered since the last check went only to Explorer.
            raise_tray_window(window);
            if reannouncements < MAX_REANNOUNCEMENTS {
                reannouncements += 1;
                registration_ends = std::time::Instant::now() + REGISTRATION_PERIOD;
                let _ = broadcast_taskbar_created();
            }
        }
        if std::time::Instant::now() < next_check {
            continue;
        }
        next_check = std::time::Instant::now()
            + std::time::Duration::from_millis(u64::from(EXPLORER_RECHECK_MS));
        if let Some(window) = window {
            // Explorer raises its own window from time to time. Applications must
            // keep finding this one first.
            raise_tray_window(window);
            publish_task_band(window);
            announcer.update(true);
            continue;
        }
        let present = super::native_taskbar::explorer_taskbar_present();
        if present && explorer_seen {
            explorer = ExplorerProcess::open();
            window = create_beside_explorer(queue, accepting).ok();
            registration_ends = std::time::Instant::now() + REGISTRATION_PERIOD;
            reannouncements = 0;
            let _ = broadcast_taskbar_created();
        }
        explorer_seen = present;
    }
    if let Some(window) = window {
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { DestroyWindow(window) };
    }
    let _ = unsafe { UnregisterClassW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), None) };
}

fn raise_tray_window(window: HWND) {
    // SAFETY: changes only the order of the window owned by this thread.
    let _ = unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
}

/// Asks one application to register its notification icons again.
pub fn request_icon_registration(process_id: u32) {
    unsafe extern "system" fn announce(hwnd: HWND, request: LPARAM) -> BOOL {
        // SAFETY: `request` is borrowed by the caller; the message has no data.
        unsafe {
            let (process_id, message) = *(request.0 as *const (u32, u32));
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == process_id {
                let _ = SendNotifyMessageW(hwnd, message, WPARAM(0), LPARAM(0));
            }
        }
        BOOL(1)
    }
    if process_id == 0 {
        return;
    }
    // SAFETY: the callback only reads the request during this call.
    unsafe {
        let request = (process_id, RegisterWindowMessageW(w!("TaskbarCreated")));
        let _ = EnumWindows(Some(announce), LPARAM(&raw const request as isize));
    }
}

fn forward_to_explorer(message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(explorer) = super::native_taskbar::explorer_taskbar() else {
        return LRESULT(0);
    };
    let mut result = 0;
    // SAFETY: the sender's payload stays valid during this synchronous relay, and
    // the timeout keeps a busy Explorer from blocking the sender.
    unsafe {
        SendMessageTimeoutW(
            explorer,
            message,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG,
            EXPLORER_REPLY_MS,
            Some(&mut result),
        );
    }
    LRESULT(result as isize)
}

/// Message, shared APPBARDATA handle and caller process of an AppBar request.
fn appbar_request(bytes: &[u8]) -> Option<(u32, usize, u32)> {
    let read = |offset: usize| {
        bytes
            .get(offset..offset + 4)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_ne_bytes)
    };
    if bytes.len() >= 0x40 {
        let handle = usize::try_from(u64::from_ne_bytes(bytes[0x30..0x38].try_into().ok()?)).ok()?;
        Some((read(0x28)?, handle, read(0x38)?))
    } else {
        Some((read(0x28)?, read(0x2c)? as usize, read(0x30)?))
    }
}

/// Replaces the hidden Explorer taskbar position with the visible taskbar.
/// Many applications place their tray windows next to this rectangle.
unsafe fn answer_taskbar_position(bytes: &[u8], rect: RECT) -> bool {
    #[link(name = "shlwapi")]
    unsafe extern "system" {
        fn SHLockShared(data: *mut core::ffi::c_void, process_id: u32) -> *mut core::ffi::c_void;
        fn SHUnlockShared(data: *mut core::ffi::c_void) -> i32;
    }
    let Some((ABM_GETTASKBARPOS, handle, process_id)) = appbar_request(bytes) else {
        return false;
    };
    if handle == 0 || process_id == 0 {
        return false;
    }
    let data = unsafe { SHLockShared(handle as *mut _, process_id) };
    if data.is_null() {
        return false;
    }
    let edge = if rect.top <= 0 { ABE_TOP } else { ABE_BOTTOM };
    let base = data.cast::<u8>();
    unsafe {
        base.add(0x0c).cast::<u32>().write_unaligned(edge);
        for (index, value) in [rect.left, rect.top, rect.right, rect.bottom]
            .into_iter()
            .enumerate()
        {
            base.add(0x10 + index * 4).cast::<i32>().write_unaligned(value);
        }
        SHUnlockShared(data);
    }
    true
}

static LAST_ICON_POINT: Mutex<Option<(i32, i32)>> = Mutex::new(None);

/// Answers `Shell_NotifyIconGetRect`: part 1 is the position and part 2 the
/// size, both packed into one result.
fn icon_rect_reply(bytes: &[u8], point: (i32, i32)) -> Option<LRESULT> {
    const EDGE: i32 = 24;
    let part = u32::from_ne_bytes(bytes.get(4..8)?.try_into().ok()?);
    let (low, high) = match part {
        1 => (point.0 - EDGE / 2, point.1 - EDGE / 2),
        2 => (EDGE, EDGE),
        _ => return None,
    };
    Some(LRESULT(
        ((low as u32 & 0xffff) | ((high as u32 & 0xffff) << 16)) as i32 as isize,
    ))
}

fn copydata_beside_explorer(
    hwnd: HWND,
    context: &WindowContext,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: WM_COPYDATA supplies a live structure for this synchronous call.
    let copy = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
    let bytes = if copy.lpData.is_null() {
        &[][..]
    } else {
        // SAFETY: Windows copied exactly cbData bytes into this process.
        unsafe { std::slice::from_raw_parts(copy.lpData.cast::<u8>(), copy.cbData as usize) }
    };
    match copy.dwData {
        COPYDATA_SIGNATURE => {
            // SAFETY: decode copies all fields before this callback returns.
            let accepted = unsafe { decode_copydata(copy, wparam.0 as isize) }.is_ok_and(|event| {
                explorer_system_icon(event.input.guid)
                    || context
                        .queue
                        .lock()
                        .is_ok_and(|mut queue| queue.push(event))
            });
            // Explorer keeps its own copy, so its tray is complete when it returns
            // and Windows still presents balloon notifications.
            let explorer = forward_to_explorer(message, wparam, lparam);
            if accepted { LRESULT(1) } else { explorer }
        }
        ICON_RECT_COPYDATA => LAST_ICON_POINT
            .lock()
            .ok()
            .and_then(|point| *point)
            .and_then(|point| icon_rect_reply(bytes, point))
            .unwrap_or_else(|| forward_to_explorer(message, wparam, lparam)),
        APPBAR_COPYDATA => {
            let reply = forward_to_explorer(message, wparam, lparam);
            if let Some(rect) = super::native_taskbar::rect_of(hwnd)
                // SAFETY: the shared block belongs to the waiting sender.
                && unsafe { answer_taskbar_position(bytes, rect) }
            {
                return LRESULT(1);
            }
            reply
        }
        _ => forward_to_explorer(message, wparam, lparam),
    }
}

unsafe extern "system" fn notify_icon_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    no_unwind(|| {
        if message == WM_NCCREATE {
            let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowContext;
        match message {
            WM_COPYDATA if !context_ptr.is_null() => {
                let context = unsafe { &*context_ptr };
                if !context.accepting.load(Ordering::Acquire) {
                    return LRESULT(0);
                }
                if context.beside_explorer {
                    return copydata_beside_explorer(hwnd, context, message, wparam, lparam);
                }
                let copy = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
                trace_copydata(copy);
                if let Ok(event) = unsafe { decode_copydata(copy, wparam.0 as isize) }
                    && context
                        .queue
                        .lock()
                        .is_ok_and(|mut queue| queue.push(event))
                {
                    LRESULT(1)
                } else {
                    LRESULT(0)
                }
            }
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                let mut owns_message_loop = true;
                if !context_ptr.is_null() {
                    unsafe {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                        owns_message_loop = !Box::from_raw(context_ptr).beside_explorer;
                    }
                }
                if owns_message_loop {
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    })
}

fn trace_copydata(copy: &COPYDATASTRUCT) {
    let Some(path) = std::env::var_os("SUPERDESKTOP_NOTIFYICON_TRACE") else {
        return;
    };
    let length = (copy.cbData as usize).min(MAX_COPYDATA_BYTES).min(64);
    let bytes = if copy.lpData.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(copy.lpData.cast::<u8>(), length) }
    };
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "dwData={} cbData={} bytes={hex}",
            copy.dwData, copy.cbData
        );
    }
}

fn no_unwind(callback: impl FnOnce() -> LRESULT) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).unwrap_or(LRESULT(0))
}

unsafe fn decode_copydata(
    copy: &COPYDATASTRUCT,
    sender_window: isize,
) -> Result<NotifyIconIngress, &'static str> {
    let length = copy.cbData as usize;
    if copy.lpData.is_null()
        || length < 8 + NotifyIconLayoutMatrix::current().v1_size as usize
        || length > MAX_COPYDATA_BYTES
    {
        return Err("notify-icon-copydata-size");
    }
    let bytes = unsafe { std::slice::from_raw_parts(copy.lpData.cast::<u8>(), length) };
    let embedded_message = u32::from_ne_bytes(
        bytes[4..8]
            .try_into()
            .map_err(|_| "notify-icon-copydata-truncated")?,
    );
    let message = if copy.dwData == COPYDATA_SIGNATURE {
        embedded_message
    } else {
        copy.dwData as u32
    };
    if message > 4 {
        return Err("notify-icon-copydata-message");
    }
    let native_offset = if copy.dwData == COPYDATA_SIGNATURE {
        8
    } else {
        0
    };
    let packed_size = (native_offset == 8)
        .then(|| bytes.get(8..12))
        .flatten()
        .and_then(|value| value.try_into().ok())
        .map(u32::from_ne_bytes)
        .filter(|size| {
            matches!(
                *size,
                PACKED_V1_SIZE | PACKED_V2_SIZE | PACKED_V3_SIZE | PACKED_V4_SIZE
            )
        });
    if let Some(cb_size) = packed_size {
        let read_u32 = |offset: usize| {
            bytes
                .get(offset..offset + 4)
                .and_then(|value| value.try_into().ok())
                .map(u32::from_ne_bytes)
                .ok_or("notify-icon-copydata-truncated")
        };
        let owner_window = read_u32(12)? as isize;
        let numeric_id = read_u32(16)?;
        let flags = read_u32(20)?;
        let callback_message = read_u32(24)?;
        let borrowed_hicon = read_u32(28)? as isize;
        let tip_units = if cb_size == PACKED_V1_SIZE { 64 } else { 128 };
        let mut tooltip_utf16 = Vec::with_capacity(tip_units);
        // Text after the terminator is uninitialized memory of the sender.
        for offset in (32..32 + tip_units * 2).step_by(2) {
            let unit = u16::from_ne_bytes(
                bytes
                    .get(offset..offset + 2)
                    .ok_or("notify-icon-copydata-truncated")?
                    .try_into()
                    .map_err(|_| "notify-icon-copydata-truncated")?,
            );
            if unit == 0 {
                break;
            }
            tooltip_utf16.push(unit);
        }
        let (state, state_mask) = if cb_size >= PACKED_V2_SIZE {
            (read_u32(288)?, read_u32(292)?)
        } else {
            (0, 0)
        };
        let (flags, visible) = visibility_fields(flags, state, state_mask);
        let read_utf16 = |start: usize, units: usize| -> Result<Vec<u16>, &'static str> {
            (start..start + units * 2)
                .step_by(2)
                .map(|offset| {
                    bytes
                        .get(offset..offset + 2)
                        .ok_or("notify-icon-copydata-truncated")
                        .and_then(|value| {
                            value
                                .try_into()
                                .map(u16::from_ne_bytes)
                                .map_err(|_| "notify-icon-copydata-truncated")
                        })
                })
                .collect()
        };
        let (info_utf16, info_title_utf16, info_flags, info_timeout_ms) =
            if flags & NIF_INFO.0 != 0 && cb_size >= PACKED_V2_SIZE {
                (
                    read_utf16(296, 256)?,
                    read_utf16(812, 64)?,
                    read_u32(940)?,
                    read_u32(808)?,
                )
            } else {
                (Vec::new(), Vec::new(), 0, 0)
            };
        let guid = if flags & NIF_GUID.0 != 0 && cb_size >= PACKED_V3_SIZE {
            Some(
                bytes
                    .get(944..960)
                    .ok_or("notify-icon-copydata-truncated")?
                    .try_into()
                    .map_err(|_| "notify-icon-copydata-truncated")?,
            )
        } else {
            None
        };
        let requested_version = (message == 4).then_some(match read_u32(808)? {
            4 => NotifyIconLayoutVersion::V4,
            3 => NotifyIconLayoutVersion::V3,
            2 => NotifyIconLayoutVersion::V2,
            _ => NotifyIconLayoutVersion::V1,
        });
        let (process_id, session_id) = owner_process_session(owner_window);
        return Ok(NotifyIconIngress {
            message,
            input: NotifyIconCopyInput {
                cb_size,
                flags,
                process_id,
                session_id,
                window_identity: owner_window,
                numeric_id,
                guid,
                callback_message,
                requested_version,
                tooltip_utf16,
                info_utf16,
                info_title_utf16,
                info_flags,
                info_timeout_ms,
                realtime: flags & NIF_REALTIME.0 != 0,
                visible,
                borrowed_hicon,
                captured_pixels: capture_pixels(flags, borrowed_hicon),
            },
        });
    }
    let mut native = NOTIFYICONDATAW::default();
    let available = length
        .saturating_sub(native_offset)
        .min(size_of::<NOTIFYICONDATAW>());
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr().add(native_offset),
            (&raw mut native).cast::<u8>(),
            available,
        );
    }
    let owner_window = if native.hWnd.0.is_null() {
        sender_window
    } else {
        native.hWnd.0 as isize
    };
    let (process_id, session_id) = owner_process_session(owner_window);
    let guid = (native.uFlags.0 & NIF_GUID.0 != 0).then(|| native.guidItem.to_u128().to_ne_bytes());
    let requested_version = (message == 4).then_some(match unsafe { native.Anonymous.uVersion } {
        4 => NotifyIconLayoutVersion::V4,
        3 => NotifyIconLayoutVersion::V3,
        2 => NotifyIconLayoutVersion::V2,
        _ => NotifyIconLayoutVersion::V1,
    });
    let (flags, visible) =
        visibility_fields(native.uFlags.0, native.dwState.0, native.dwStateMask.0);
    Ok(NotifyIconIngress {
        message,
        input: NotifyIconCopyInput {
            cb_size: native.cbSize,
            flags,
            process_id,
            session_id,
            window_identity: owner_window,
            numeric_id: native.uID,
            guid,
            callback_message: native.uCallbackMessage,
            requested_version,
            tooltip_utf16: native
                .szTip
                .iter()
                .copied()
                .take_while(|unit| *unit != 0)
                .collect(),
            info_utf16: if native.uFlags.0 & NIF_INFO.0 != 0 {
                native.szInfo.to_vec()
            } else {
                Vec::new()
            },
            info_title_utf16: if native.uFlags.0 & NIF_INFO.0 != 0 {
                native.szInfoTitle.to_vec()
            } else {
                Vec::new()
            },
            info_flags: if native.uFlags.0 & NIF_INFO.0 != 0 {
                native.dwInfoFlags.0
            } else {
                0
            },
            info_timeout_ms: if native.uFlags.0 & NIF_INFO.0 != 0 {
                unsafe { native.Anonymous.uTimeout }
            } else {
                0
            },
            realtime: native.uFlags.0 & NIF_REALTIME.0 != 0,
            visible,
            borrowed_hicon: native.hIcon.0 as isize,
            captured_pixels: capture_pixels(flags, native.hIcon.0 as isize),
        },
    })
}

/// `NIS_HIDDEN` applies only when both the flag and the mask select it.
fn visibility_fields(flags: u32, state: u32, mask: u32) -> (u32, bool) {
    if flags & NIF_STATE.0 != 0 && mask & 1 != 0 {
        (flags, state & 1 == 0)
    } else {
        (flags & !NIF_STATE.0, true)
    }
}

fn tray_icon_pixels(icon: isize) -> Option<IconData> {
    let edge = super::icon::hicon_edge(icon).unwrap_or(ICON_EDGE);
    super::icon::borrowed_hicon_rgba(icon, edge.clamp(16, 64))
}

/// The sender may destroy its icon as soon as this call returns.
fn capture_pixels(flags: u32, icon: isize) -> Option<IconData> {
    (flags & NIF_ICON.0 != 0 && icon != 0)
        .then(|| tray_icon_pixels(icon))
        .flatten()
}

fn owner_process_session(owner_window: isize) -> (u32, u32) {
    let mut process_id = 0u32;
    if owner_window != 0 {
        unsafe {
            GetWindowThreadProcessId(HWND(owner_window as *mut _), Some(&mut process_id));
        }
    }
    let mut session_id = 0u32;
    if process_id != 0 {
        unsafe {
            ProcessIdToSessionId(process_id, &mut session_id);
        }
    }
    (process_id, session_id)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotifyIconLayoutMatrix {
    pub v1_size: u32,
    pub v2_size: u32,
    pub v3_size: u32,
    pub v4_size: u32,
}

impl NotifyIconLayoutMatrix {
    pub fn current() -> Self {
        Self {
            v1_size: (offset_of!(NOTIFYICONDATAW, szTip) + 64 * size_of::<u16>()) as u32,
            v2_size: offset_of!(NOTIFYICONDATAW, guidItem) as u32,
            v3_size: offset_of!(NOTIFYICONDATAW, hBalloonIcon) as u32,
            v4_size: size_of::<NOTIFYICONDATAW>() as u32,
        }
    }

    pub fn version_for_size(self, size: u32) -> Option<NotifyIconLayoutVersion> {
        match size {
            value if value == self.v1_size || value == PACKED_V1_SIZE => {
                Some(NotifyIconLayoutVersion::V1)
            }
            value if value == self.v2_size || value == PACKED_V2_SIZE => {
                Some(NotifyIconLayoutVersion::V2)
            }
            value if value == self.v3_size || value == PACKED_V3_SIZE => {
                Some(NotifyIconLayoutVersion::V3)
            }
            value if value == self.v4_size || value == PACKED_V4_SIZE => {
                Some(NotifyIconLayoutVersion::V4)
            }
            _ => None,
        }
    }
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
    /// Pixels copied while the sender was still waiting for its reply.
    pub captured_pixels: Option<IconData>,
}

/// Applies only the fields an `NIM_MODIFY` request selected. A repeated add
/// also keeps the callback version chosen earlier.
pub fn merge_notify_icon(
    current: &OwnedNotifyIcon,
    mut update: OwnedNotifyIcon,
    input: &NotifyIconCopyInput,
) -> OwnedNotifyIcon {
    if input.flags & NIF_MESSAGE.0 == 0 {
        update.callback.message_id = current.callback.message_id;
    }
    if input.requested_version.is_none() {
        update.callback.negotiated_version = current.callback.negotiated_version;
    }
    if input.flags & NIF_TIP.0 == 0 {
        update.tooltip.clone_from(&current.tooltip);
    }
    if input.flags & NIF_ICON.0 == 0 {
        update.pixels.clone_from(&current.pixels);
    }
    if input.flags & NIF_STATE.0 == 0 {
        update.visible = current.visible;
    }
    update
}

pub fn copy_notify_icon(
    input: &NotifyIconCopyInput,
    generation: u64,
    validate_live_window: bool,
) -> Result<OwnedNotifyIcon, &'static str> {
    NotifyIconLayoutMatrix::current()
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
    // A 128-unit tooltip can end in the middle of a surrogate pair.
    let tooltip = if input.flags & NIF_TIP.0 != 0 {
        String::from_utf16_lossy(&input.tooltip_utf16[..tooltip_length])
    } else {
        String::new()
    };
    let decode_info = |units: &[u16]| {
        let length = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        String::from_utf16_lossy(&units[..length])
    };
    let notification = if input.flags & NIF_INFO.0 != 0 {
        let body = decode_info(&input.info_utf16);
        let title = decode_info(&input.info_title_utf16);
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
    // A null icon is the empty half of a blinking icon.
    let pixels = if input.flags & NIF_ICON.0 != 0 && input.borrowed_hicon != 0 {
        Some(match &input.captured_pixels {
            Some(pixels) => pixels.clone(),
            None => tray_icon_pixels(input.borrowed_hicon)
                .ok_or("notify-icon-copy-failed")?,
        })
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
            guid: (input.flags & NIF_GUID.0 != 0)
                .then_some(input.guid)
                .flatten(),
        },
        callback: NotifyIconCallbackRoute {
            message_id: input.callback_message,
            // The structure size does not select callback behavior. Icons keep the
            // original messages until the application sends NIM_SETVERSION.
            negotiated_version: input
                .requested_version
                .unwrap_or(NotifyIconLayoutVersion::V1),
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

pub fn validate_window_owner(
    window_identity: isize,
    expected_process_id: u32,
    expected_session_id: u32,
) -> Result<(), &'static str> {
    if window_identity == 0 || expected_process_id == 0 {
        return Err("notify-icon-owner-null");
    }
    let hwnd = HWND(window_identity as *mut core::ffi::c_void);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err("notify-icon-owner-window-dead");
    }
    let mut process_id = 0u32;
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) } == 0
        || process_id != expected_process_id
    {
        return Err("notify-icon-owner-process-mismatch");
    }
    let mut session_id = 0u32;
    if unsafe { ProcessIdToSessionId(process_id, &mut session_id) } == 0
        || session_id != expected_session_id
    {
        return Err("notify-icon-owner-session-mismatch");
    }
    Ok(())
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
    let event = primary_event(icon.callback.negotiated_version, kind);
    payload_for_event(icon, event, cursor_x, cursor_y)
}

fn primary_event(version: NotifyIconLayoutVersion, kind: NotificationEventKind) -> u32 {
    match (version, kind) {
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Activate) => NIN_SELECT,
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Focus) => NIN_KEYSELECT,
        (_, NotificationEventKind::Activate) => WM_LBUTTONUP,
        (NotifyIconLayoutVersion::V4, NotificationEventKind::Context) => WM_CONTEXTMENU,
        (_, NotificationEventKind::Context) => WM_RBUTTONUP,
        (_, NotificationEventKind::Hover) => WM_MOUSEMOVE,
        (_, NotificationEventKind::Focus) => NIN_KEYSELECT,
    }
}

/// The complete message sequence Explorer sends. Many applications react only to
/// the button messages, a double click, or `WM_CONTEXTMENU`.
fn event_sequence(
    version: NotifyIconLayoutVersion,
    kind: NotificationEventKind,
    double_click: bool,
) -> Vec<u32> {
    let modern = matches!(
        version,
        NotifyIconLayoutVersion::V3 | NotifyIconLayoutVersion::V4
    );
    match kind {
        NotificationEventKind::Activate => {
            let mut events = vec![
                if double_click {
                    WM_LBUTTONDBLCLK
                } else {
                    WM_LBUTTONDOWN
                },
                WM_LBUTTONUP,
            ];
            if modern {
                events.push(NIN_SELECT);
            }
            events
        }
        NotificationEventKind::Context => {
            let mut events = vec![WM_RBUTTONDOWN, WM_RBUTTONUP];
            if modern {
                events.push(WM_CONTEXTMENU);
            }
            events
        }
        NotificationEventKind::Hover | NotificationEventKind::Focus => {
            vec![primary_event(version, kind)]
        }
    }
}

fn payload_for_event(
    icon: &OwnedNotifyIcon,
    event: u32,
    cursor_x: i32,
    cursor_y: i32,
) -> NotifyIconCallbackPayload {
    let numeric_id = icon.identity.numeric_id;
    if icon.callback.negotiated_version == NotifyIconLayoutVersion::V4 {
        NotifyIconCallbackPayload {
            message: icon.callback.message_id,
            wparam: usize::from(cursor_x as u16) | (usize::from(cursor_y as u16) << 16),
            lparam: ((event & 0xffff) | (numeric_id << 16)) as i32 as isize,
        }
    } else {
        NotifyIconCallbackPayload {
            message: icon.callback.message_id,
            wparam: numeric_id as usize,
            lparam: event as isize,
        }
    }
}

pub fn deliver_callback(
    icon: &OwnedNotifyIcon,
    kind: NotificationEventKind,
) -> Result<(), &'static str> {
    validate_window_owner(
        icon.client.window_identity as isize,
        icon.client.process_id,
        icon.client.session_id,
    )?;
    if icon.callback.message_id == 0 {
        return Ok(());
    }
    let mut cursor = POINT::default();
    // SAFETY: cursor is local writable storage; failure falls back to the documented zero point.
    let _ = unsafe { GetCursorPos(&mut cursor) };
    if kind != NotificationEventKind::Hover
        && let Ok(mut point) = LAST_ICON_POINT.lock()
    {
        *point = Some((cursor.x, cursor.y));
    }
    let owner = HWND(icon.client.window_identity as isize as *mut _);
    if kind == NotificationEventKind::Context {
        // Explorer gives the target foreground permission before the callback so the
        // application's TrackPopupMenu result is not immediately dismissed.
        let _ = unsafe { SetForegroundWindow(owner) };
    }
    let double_click = kind == NotificationEventKind::Activate && completes_double_click(icon);
    for event in event_sequence(icon.callback.negotiated_version, kind, double_click) {
        let payload = payload_for_event(icon, event, cursor.x, cursor.y);
        unsafe {
            PostMessageW(
                Some(owner),
                payload.message,
                WPARAM(payload.wparam),
                LPARAM(payload.lparam),
            )
        }
        .map_err(|_| "notify-icon-callback-post")?;
    }
    Ok(())
}

fn completes_double_click(icon: &OwnedNotifyIcon) -> bool {
    static LAST: Mutex<Option<(i64, u32, std::time::Instant)>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    let current = (icon.client.window_identity, icon.identity.numeric_id);
    // SAFETY: read-only system timing query.
    let limit = std::time::Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
    let double_click = last
        .take()
        .is_some_and(|(window, id, at)| (window, id) == current && at.elapsed() <= limit);
    if !double_click {
        *last = Some((current.0, current.1, std::time::Instant::now()));
    }
    double_click
}

pub fn broadcast_taskbar_created() -> Result<u32, &'static str> {
    let message = taskbar_created_message()?;
    unsafe { PostMessageW(Some(HWND_BROADCAST), message, WPARAM(0), LPARAM(0)) }
        .map_err(|_| "notify-icon-taskbar-created-broadcast")?;
    Ok(message)
}

pub fn taskbar_created_message() -> Result<u32, &'static str> {
    let message = unsafe { RegisterWindowMessageW(PCWSTR(TASKBAR_CREATED.as_ptr())) };
    if message == 0 {
        return Err("notify-icon-taskbar-created-register");
    }
    Ok(message)
}

pub fn current_console_owner() -> Option<(u32, u32, isize)> {
    use windows::Win32::System::{Console::GetConsoleWindow, Threading::GetCurrentProcessId};
    let hwnd = unsafe { GetConsoleWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let process_id = unsafe { GetCurrentProcessId() };
    let mut session_id = 0u32;
    if unsafe { ProcessIdToSessionId(process_id, &mut session_id) } == 0 {
        return None;
    }
    Some((process_id, session_id, hwnd.0 as isize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        System::{Console::GetConsoleWindow, Threading::GetCurrentProcessId},
        UI::WindowsAndMessaging::{IDI_APPLICATION, LoadIconW},
    };

    fn fixture() -> NotifyIconCopyInput {
        NotifyIconCopyInput {
            cb_size: NotifyIconLayoutMatrix::current().v4_size,
            flags: NIF_MESSAGE.0 | NIF_TIP.0,
            process_id: 42,
            session_id: 1,
            window_identity: 100,
            numeric_id: 7,
            guid: None,
            callback_message: 0x500,
            requested_version: Some(NotifyIconLayoutVersion::V4),
            tooltip_utf16: "Owned tooltip".encode_utf16().collect(),
            info_utf16: Vec::new(),
            info_title_utf16: Vec::new(),
            info_flags: 0,
            info_timeout_ms: 0,
            realtime: false,
            visible: true,
            borrowed_hicon: 0,
            captured_pixels: None,
        }
    }

    fn ingress(message: u32, id: u32) -> NotifyIconIngress {
        let mut input = fixture();
        input.numeric_id = id;
        NotifyIconIngress { message, input }
    }

    #[test]
    fn task_buttons_are_announced_once_per_task_band() {
        let windows = |values: &[isize]| values.iter().copied().collect::<BTreeSet<_>>();
        let mut beside = TaskButtonAnnouncer::default();
        assert!(beside.pending(0, windows(&[1]), true).is_empty());
        assert_eq!(beside.pending(7, windows(&[1, 2]), true), [1, 2]);
        assert!(beside.pending(7, windows(&[1, 2, 3]), true).is_empty());
        assert_eq!(beside.pending(8, windows(&[2, 3]), true), [2, 3]);
        let mut shell = TaskButtonAnnouncer::default();
        assert_eq!(shell.pending(7, windows(&[1]), false), [1]);
        assert_eq!(shell.pending(7, windows(&[1, 4]), false), [4]);
        assert!(shell.pending(7, windows(&[4]), false).is_empty());
        assert_eq!(shell.pending(7, windows(&[1, 4]), false), [1]);
    }

    #[test]
    fn supported_layout_matrix_is_strict_and_monotonic() {
        let matrix = NotifyIconLayoutMatrix::current();
        assert!(matrix.v1_size < matrix.v2_size);
        assert!(matrix.v2_size < matrix.v3_size);
        assert!(matrix.v3_size < matrix.v4_size);
        for (size, version) in [
            (matrix.v1_size, NotifyIconLayoutVersion::V1),
            (matrix.v2_size, NotifyIconLayoutVersion::V2),
            (matrix.v3_size, NotifyIconLayoutVersion::V3),
            (matrix.v4_size, NotifyIconLayoutVersion::V4),
        ] {
            assert_eq!(matrix.version_for_size(size), Some(version));
        }
        assert_eq!(matrix.version_for_size(matrix.v4_size - 1), None);
    }

    #[test]
    fn owned_copy_preserves_identity_tooltip_callback_and_state() {
        let icon = copy_notify_icon(&fixture(), 9, false).unwrap();
        assert_eq!(icon.client.process_id, 42);
        assert_eq!(icon.identity.numeric_id, 7);
        assert_eq!(icon.tooltip, "Owned tooltip");
        assert!(icon.visible);
        assert_eq!(icon.generation, 9);
        assert!(icon.pixels.is_none());
    }

    #[test]
    fn malformed_layout_flags_tooltip_owner_and_icon_fail_closed() {
        let _guard = super::super::icon::ICON_TEST_LOCK.lock().unwrap();
        let mut input = fixture();
        input.cb_size = 1;
        assert_eq!(
            copy_notify_icon(&input, 1, false),
            Err("notify-icon-unsupported-layout")
        );
        let mut input = fixture();
        input.flags |= 1 << 31;
        assert_eq!(
            copy_notify_icon(&input, 1, false),
            Err("notify-icon-unsupported-flags")
        );
        let mut input = fixture();
        input.tooltip_utf16 = vec![b'x' as u16; 129];
        assert_eq!(
            copy_notify_icon(&input, 1, false),
            Err("notify-icon-tooltip-capacity")
        );
        let mut input = fixture();
        input.process_id = 0;
        assert_eq!(
            copy_notify_icon(&input, 1, true),
            Err("notify-icon-owner-null")
        );
        let mut input = fixture();
        input.flags |= NIF_ICON.0;
        input.borrowed_hicon = 1;
        assert_eq!(
            copy_notify_icon(&input, 1, false),
            Err("notify-icon-copy-failed")
        );
        let mut input = fixture();
        input.flags |= NIF_INFO.0;
        input.info_utf16 = vec![0xd800];
        assert_eq!(
            copy_notify_icon(&input, 1, false).unwrap().notification.unwrap().body,
            "\u{fffd}"
        );
        let mut input = fixture();
        input.flags |= NIF_INFO.0;
        input.info_utf16 = vec![b'x' as u16; 257];
        assert_eq!(
            copy_notify_icon(&input, 1, false),
            Err("notify-icon-info-capacity")
        );
    }

    #[test]
    fn live_owner_session_and_reuse_validation_fail_closed() {
        assert_eq!(
            validate_window_owner(1, 1, 1),
            Err("notify-icon-owner-window-dead")
        );
        let hwnd = unsafe { GetConsoleWindow() };
        if hwnd.0.is_null() {
            return;
        }
        let process_id = unsafe { GetCurrentProcessId() };
        let mut session_id = 0u32;
        assert_ne!(
            unsafe { ProcessIdToSessionId(process_id, &mut session_id) },
            0
        );
        validate_window_owner(hwnd.0 as isize, process_id, session_id).unwrap();
        assert_eq!(
            validate_window_owner(hwnd.0 as isize, process_id.wrapping_add(1), session_id),
            Err("notify-icon-owner-process-mismatch")
        );
        assert_eq!(
            validate_window_owner(hwnd.0 as isize, process_id, session_id.wrapping_add(1)),
            Err("notify-icon-owner-session-mismatch")
        );
    }

    #[test]
    fn borrowed_system_hicon_copies_pixels_without_transferring_ownership() {
        let _guard = super::super::icon::ICON_TEST_LOCK.lock().unwrap();
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap();
        let first = super::super::icon::borrowed_hicon_rgba(icon.0 as isize, ICON_EDGE).unwrap();
        let second = super::super::icon::borrowed_hicon_rgba(icon.0 as isize, ICON_EDGE).unwrap();
        assert_eq!(first, second);
        assert!(super::super::icon::valid_icon_data(&first));
    }

    #[test]
    fn copydata_transport_copies_supported_payload_before_return() {
        let mut native = NOTIFYICONDATAW {
            cbSize: NotifyIconLayoutMatrix::current().v4_size,
            hWnd: HWND(100usize as *mut _),
            uID: 77,
            uFlags: windows::Win32::UI::Shell::NIF_MESSAGE | NIF_TIP | NIF_INFO | NIF_REALTIME,
            uCallbackMessage: 0x501,
            ..NOTIFYICONDATAW::default()
        };
        for (destination, source) in native.szTip.iter_mut().zip("Transport tip".encode_utf16()) {
            *destination = source;
        }
        for (destination, source) in native
            .szInfoTitle
            .iter_mut()
            .zip("Build warning".encode_utf16())
        {
            *destination = source;
        }
        for (destination, source) in native
            .szInfo
            .iter_mut()
            .zip("Attention required".encode_utf16())
        {
            *destination = source;
        }
        native.dwInfoFlags = windows::Win32::UI::Shell::NIIF_WARNING;
        native.Anonymous.uTimeout = 7_000;
        let mut payload = vec![0u8; 8 + size_of::<NOTIFYICONDATAW>()];
        payload[..4].copy_from_slice(&1u32.to_ne_bytes());
        payload[4..8].copy_from_slice(&0u32.to_ne_bytes());
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const native).cast::<u8>(),
                payload.as_mut_ptr().add(8),
                size_of::<NOTIFYICONDATAW>(),
            );
        }
        let copy = COPYDATASTRUCT {
            dwData: COPYDATA_SIGNATURE,
            cbData: payload.len() as u32,
            lpData: payload.as_mut_ptr().cast(),
        };
        let mut ingress = unsafe { decode_copydata(&copy, 100) }.unwrap();
        assert_eq!(ingress.message, 0);
        assert_eq!(ingress.input.numeric_id, 77);
        assert_eq!(ingress.input.callback_message, 0x501);
        assert_eq!(ingress.input.tooltip_utf16[0], b'T' as u16);
        assert_eq!(ingress.input.info_title_utf16[0], b'B' as u16);
        assert_eq!(ingress.input.info_utf16[0], b'A' as u16);
        assert_eq!(ingress.input.info_flags & 0xf, 2);
        assert_eq!(ingress.input.info_timeout_ms, 7_000);
        assert!(ingress.input.realtime);
        ingress.input.process_id = 42;
        ingress.input.session_id = 1;
        ingress.input.window_identity = 100;
        let icon = copy_notify_icon(&ingress.input, 9, false).unwrap();
        let notification = icon.notification.unwrap();
        assert_eq!(notification.title, "Build warning");
        assert_eq!(notification.body, "Attention required");
        assert_eq!(notification.severity, NotificationSeverity::Warning);
    }

    #[test]
    fn explorer_owned_shell_tray_identity_blocks_preview_collision() {
        let existing = unsafe { FindWindowW(PCWSTR(COMPATIBILITY_CLASS.as_ptr()), PCWSTR::null()) };
        if existing.is_ok_and(|window| !window.0.is_null()) {
            assert!(matches!(
                NotifyIconCompatibilityWindow::start(),
                Err("notify-icon-shell-tray-window-exists")
            ));
        }
    }

    #[test]
    fn ingress_queue_coalesces_modifies_and_preserves_protected_delete() {
        let mut queue = NotifyIconIngressQueue::default();
        assert!(queue.push(ingress(1, 1)));
        assert!(queue.push(ingress(1, 1)));
        assert_eq!(queue.len(), 1);
        for id in 2..=MAX_NOTIFY_ICON_INGRESS as u32 {
            assert!(queue.push(ingress(1, id)));
        }
        assert_eq!(queue.len(), MAX_NOTIFY_ICON_INGRESS);
        assert!(queue.push(ingress(2, 999)));
        assert!(queue.overflowed());
        assert_eq!(queue.len(), MAX_NOTIFY_ICON_INGRESS);
        assert!(std::iter::from_fn(|| queue.pop()).any(|event| event.message == 2));
    }

    #[test]
    fn callback_panic_and_repeated_teardown_are_fenced() {
        assert_eq!(no_unwind(|| panic!("fixture callback panic")), LRESULT(0));
        let mut window = NotifyIconCompatibilityWindow {
            hwnd: 0,
            thread_id: 0,
            accepting: Arc::new(AtomicBool::new(true)),
            thread: None,
        };
        window.teardown();
        window.teardown();
        assert_eq!(window.hwnd_identity(), 0);
    }

    #[test]
    fn callback_payload_negotiates_v4_and_legacy_without_borrowed_state() {
        let mut input = fixture();
        input.numeric_id = 77;
        let mut icon = copy_notify_icon(&input, 1, false).unwrap();
        let v4 = callback_payload(&icon, NotificationEventKind::Activate);
        assert_eq!(v4.message, input.callback_message);
        assert_eq!(v4.wparam, 0);
        assert_eq!(v4.lparam as u32 & 0xffff, NIN_SELECT);
        assert_eq!(v4.lparam as u32 >> 16, 77);
        let context = callback_payload_at(&icon, NotificationEventKind::Context, -10, 700);
        assert_eq!(context.wparam as u32 & 0xffff, (-10_i16) as u16 as u32);
        assert_eq!(context.wparam as u32 >> 16, 700);
        assert_eq!(context.lparam as u32 & 0xffff, WM_CONTEXTMENU);
        let production = include_str!("notify_icon_compat.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let foreground = production.find("SetForegroundWindow(owner)").unwrap();
        let post = production[foreground..].find("PostMessageW(").unwrap() + foreground;
        assert!(foreground < post);
        icon.callback.negotiated_version = NotifyIconLayoutVersion::V2;
        let legacy = callback_payload(&icon, NotificationEventKind::Context);
        assert_eq!(legacy.wparam, 77);
        assert_eq!(legacy.lparam as u32, WM_RBUTTONUP);
        assert_eq!(
            deliver_callback(&icon, NotificationEventKind::Activate),
            Err("notify-icon-owner-window-dead")
        );
        assert!(taskbar_created_message().is_ok_and(|message| message >= 0xc000));
    }

    #[test]
    fn partial_updates_keep_every_field_they_did_not_select() {
        let mut input = fixture();
        input.requested_version = None;
        let mut current = copy_notify_icon(&input, 1, false).unwrap();
        assert_eq!(current.callback.negotiated_version, NotifyIconLayoutVersion::V1);
        current.callback.negotiated_version = NotifyIconLayoutVersion::V4;
        current.visible = false;
        current.pixels = Some(IconData { width: 1, height: 1, rgba: vec![1, 2, 3, 4] });
        input.flags = NIF_TIP.0;
        input.callback_message = 0;
        input.tooltip_utf16 = "New".encode_utf16().collect();
        let merged = merge_notify_icon(
            &current,
            copy_notify_icon(&input, 2, false).unwrap(),
            &input,
        );
        assert_eq!(merged.tooltip, "New");
        assert_eq!(merged.callback, current.callback);
        assert_eq!(merged.pixels, current.pixels);
        assert!(!merged.visible);
        assert_eq!(merged.generation, 2);
        input.flags = NIF_ICON.0;
        let blank = merge_notify_icon(
            &merged,
            copy_notify_icon(&input, 3, false).unwrap(),
            &input,
        );
        assert_eq!(blank.pixels, None);
        assert_eq!(blank.tooltip, "New");
    }

    #[test]
    fn hidden_state_requires_its_flag_and_mask() {
        assert_eq!(visibility_fields(NIF_STATE.0, 1, 1), (NIF_STATE.0, false));
        assert_eq!(visibility_fields(NIF_STATE.0, 0, 1), (NIF_STATE.0, true));
        assert_eq!(visibility_fields(NIF_STATE.0, 1, 0), (0, true));
        assert_eq!(visibility_fields(NIF_TIP.0, 1, 1), (NIF_TIP.0, true));
    }

    #[test]
    fn clicks_follow_the_complete_explorer_sequence() {
        use NotificationEventKind::{Activate, Context};
        use NotifyIconLayoutVersion::{V1, V3, V4};
        assert_eq!(event_sequence(V1, Activate, false), [WM_LBUTTONDOWN, WM_LBUTTONUP]);
        assert_eq!(
            event_sequence(V4, Activate, false),
            [WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT]
        );
        assert_eq!(event_sequence(V1, Activate, true), [WM_LBUTTONDBLCLK, WM_LBUTTONUP]);
        assert_eq!(event_sequence(V1, Context, false), [WM_RBUTTONDOWN, WM_RBUTTONUP]);
        assert_eq!(
            event_sequence(V3, Context, false),
            [WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU]
        );
    }

    #[test]
    fn partial_updates_are_not_coalesced_over_other_fields() {
        let mut queue = NotifyIconIngressQueue::default();
        let mut icon = ingress(1, 1);
        icon.input.flags = NIF_ICON.0;
        let mut tip = icon.clone();
        tip.input.flags = NIF_TIP.0;
        assert!(queue.push(icon));
        assert!(queue.push(tip.clone()));
        assert!(queue.push(tip));
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn appbar_and_icon_rect_requests_use_the_windows_wire_layout() {
        let mut bytes = vec![0_u8; 0x40];
        bytes[0x28..0x2c].copy_from_slice(&ABM_GETTASKBARPOS.to_ne_bytes());
        bytes[0x30..0x38].copy_from_slice(&0x1234_u64.to_ne_bytes());
        bytes[0x38..0x3c].copy_from_slice(&77_u32.to_ne_bytes());
        assert_eq!(appbar_request(&bytes), Some((ABM_GETTASKBARPOS, 0x1234, 77)));
        assert_eq!(appbar_request(&bytes[..0x20]), None);
        let mut query = vec![0_u8; 40];
        query[4] = 1;
        assert_eq!(
            icon_rect_reply(&query, (112, 212)),
            Some(LRESULT((200_isize << 16) | 100))
        );
        query[4] = 2;
        assert_eq!(icon_rect_reply(&query, (0, 0)), Some(LRESULT((24 << 16) | 24)));
        query[4] = 9;
        assert_eq!(icon_rect_reply(&query, (0, 0)), None);
    }

    #[test]
    fn explorer_status_icons_are_recognized_by_guid() {
        let volume = [
            0x73, 0xae, 0x20, 0x78, 0xe3, 0x23, 0x29, 0x42, 0x82, 0xc1, 0xe4, 0x1c, 0xb6, 0x7d,
            0x5b, 0x9c,
        ];
        assert!(explorer_system_icon(Some(volume)));
        assert!(!explorer_system_icon(Some([0; 16])));
        assert!(!explorer_system_icon(None));
    }
}
