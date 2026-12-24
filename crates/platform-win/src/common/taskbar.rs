//! Owned taskbar window snapshots and validated foreground effects.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    marker::PhantomData,
    mem::size_of,
    os::windows::fs::MetadataExt,
    panic::{AssertUnwindSafe, catch_unwind},
    process::{Command, Stdio},
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_PARENTCHANGE, EVENT_OBJECT_SHOW,
    EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_DESKTOPSWITCH,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WS_CHILD,
};
use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_OPERATION_ABORTED, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, RECT,
        SetLastError, WPARAM,
    },
    Graphics::Gdi::{
        ClientToScreen, CreateRectRgn, DeleteObject, GetMonitorInfoW, HGDIOBJ,
        MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow, SetWindowRgn,
    },
    System::SystemInformation::GetWindowsDirectoryW,
    System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            EnumWindows, GA_ROOT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClientRect,
            GetCursorPos, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetSystemMetrics,
            GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, GetWindowThreadProcessId, HTCLIENT, HTTOP, HWND_TOPMOST, IsIconic,
            IsWindow, IsWindowVisible, PBT_APMRESUMEAUTOMATIC, PostMessageW,
            RegisterWindowMessageW, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SPI_SETHIGHCONTRAST,
            SPI_SETWORKAREA, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNA,
            SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
            SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPlacement,
            SetWindowPos, ShowWindow, ShowWindowAsync, WINDOWPLACEMENT, WM_CLOSE, WM_DISPLAYCHANGE,
            WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_NCHITTEST,
            WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_SIZING, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMECHANGE,
            WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WPF_SETMINPOSITION, WS_CAPTION,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME, WindowFromPoint,
        },
    },
};
use settings_store::TaskbarEdge;
use windows::core::{BOOL, PWSTR, w};

use super::ffi_boundary::{CallbackFence, CallbackResult};

const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;
const DWMWA_CLOAKED: u32 = 14;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_BORDER_COLOR: u32 = 34;
const DWMWCP_DONOTROUND: u32 = 1;
const DWMWA_COLOR_NONE: u32 = 0xffff_fffe;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const TASKBAR_RESIZE_SUBCLASS_ID: usize = 0x5253_5a45;
const TASKBAR_LOCKED: usize = 1;
const TASKBAR_DOCKED_TOP: usize = 2;
const REVEAL_DOCKED_TOP: u32 = 1 << 31;
static TASKBAR_AUTO_HIDE_REVEAL_MESSAGE: OnceLock<u32> = OnceLock::new();
thread_local! {
    static TASKBAR_RESIZE_SESSIONS: RefCell<BTreeSet<isize>> = const { RefCell::new(BTreeSet::new()) };
    static SUPPRESSED_TASKBARS: RefCell<BTreeSet<isize>> = const { RefCell::new(BTreeSet::new()) };
    static TASKBAR_DISPLAY_EVENTS: Cell<TaskbarDisplayEvents> =
        const { Cell::new(TaskbarDisplayEvents { geometry_changed: false, resumed: false, clock_changed: false }) };
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TaskbarDisplayEvents {
    pub geometry_changed: bool,
    pub resumed: bool,
    pub clock_changed: bool,
}

pub fn take_owned_taskbar_display_events() -> TaskbarDisplayEvents {
    TASKBAR_DISPLAY_EVENTS.take()
}

pub fn open_volume_mixer() -> Result<(), String> {
    const VOLUME_MIXER_SETTINGS: &str = "ms-settings:apps-volume";
    super::desktop::launch_settings_uri(VOLUME_MIXER_SETTINGS)
        .map_err(|error| format!("volume mixer launch failed: {error:?}"))
}

pub fn open_sound_settings() -> Result<(), String> {
    const SOUND_SETTINGS: &str = "ms-settings:sound";
    super::desktop::launch_settings_uri(SOUND_SETTINGS)
        .map_err(|error| format!("sound settings launch failed: {error:?}"))
}

fn quantized_taskbar_outer_height(proposed_height: i32, dpi: u32) -> (u8, i32) {
    let row_height = ((40u32.saturating_mul(dpi.max(96)) + 48) / 96).max(1) as i32;
    let rows = ((proposed_height.max(1) + row_height / 2) / row_height).clamp(1, 3) as u8;
    (rows, row_height * i32::from(rows))
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: HWND, attribute: u32, value: *mut c_void, size: u32) -> i32;
    fn DwmSetWindowAttribute(hwnd: HWND, attribute: u32, value: *const c_void, size: u32) -> i32;
}

unsafe extern "system" fn taskbar_resize_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    ref_data: usize,
) -> LRESULT {
    let appearance_changed = matches!(message, WM_SYSCOLORCHANGE | WM_THEMECHANGED)
        || (message == WM_SETTINGCHANGE
            && (wparam.0 == 0 || wparam.0 == SPI_SETHIGHCONTRAST.0 as usize));
    let appearance_change_queued = appearance_changed && super::appearance::invalidate_system_appearance();
    let geometry_changed = matches!(message, WM_DISPLAYCHANGE | WM_DPICHANGED)
        || (message == WM_SETTINGCHANGE && wparam.0 == SPI_SETWORKAREA.0 as usize);
    let resumed = message == WM_POWERBROADCAST && wparam.0 == PBT_APMRESUMEAUTOMATIC as usize;
    let clock_changed = message == WM_TIMECHANGE;
    let display_change_queued = if geometry_changed || resumed || clock_changed {
        let recorded = TASKBAR_DISPLAY_EVENTS.try_with(|pending| {
            let previous = pending.get();
            let mut events = previous;
            events.geometry_changed |= geometry_changed;
            events.resumed |= resumed;
            events.clock_changed |= clock_changed;
            pending.set(events);
            events != previous
        });
        matches!(recorded, Ok(true))
    } else {
        false
    };
    if appearance_change_queued || display_change_queued {
        let _ = catch_unwind(AssertUnwindSafe(request_taskbar_refresh));
    }
    let docked_top = ref_data & TASKBAR_DOCKED_TOP != 0;
    if TASKBAR_AUTO_HIDE_REVEAL_MESSAGE
        .get()
        .is_some_and(|registered| *registered != 0 && message == *registered)
    {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut client = RECT::default();
            if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
                let packed = lparam.0 as u64;
                let client_top = (packed >> 32) as u32 as i32;
                let height_and_edge = packed as u32;
                if (height_and_edge & REVEAL_DOCKED_TOP != 0) != docked_top {
                    return;
                }
                let client_height = (height_and_edge & !REVEAL_DOCKED_TOP) as i32;
                let _ = set_owned_taskbar_auto_hide_clip(hwnd.0 as isize, false);
                let _ = configure_and_show_taskbar_window(
                    hwnd.0 as isize,
                    wparam.0 as i32,
                    client_top,
                    client.right - client.left,
                    client_height,
                );
            }
        }));
        return LRESULT(0);
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        TASKBAR_RESIZE_SESSIONS.with(|sessions| match message {
            WM_ENTERSIZEMOVE => {
                sessions.borrow_mut().insert(hwnd.0 as isize);
            }
            WM_EXITSIZEMOVE | WM_NCDESTROY => {
                sessions.borrow_mut().remove(&(hwnd.0 as isize));
            }
            _ => {}
        });
    }));
    if message == WM_NCDESTROY {
        let _ = SUPPRESSED_TASKBARS
            .try_with(|taskbars| taskbars.borrow_mut().remove(&(hwnd.0 as isize)));
        unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(taskbar_resize_subclass_proc), id);
        }
    }
    if message == WM_NCHITTEST && ref_data & TASKBAR_LOCKED != 0 {
        return LRESULT(HTCLIENT as isize);
    }
    if message == WM_NCHITTEST {
        let mut window_rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut window_rect) }.is_ok() {
            let cursor_y = (lparam.0 >> 16) as i16 as i32;
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let resize_band = ((12u32.saturating_mul(dpi) + 48) / 96).max(1) as i32;
            if docked_top && cursor_y >= window_rect.bottom - resize_band {
                return LRESULT(windows::Win32::UI::WindowsAndMessaging::HTBOTTOM as isize);
            }
            if !docked_top && cursor_y <= window_rect.top + resize_band {
                return LRESULT(HTTOP as isize);
            }
        }
    }
    if message == WM_SIZING
        && if docked_top {
            use windows::Win32::UI::WindowsAndMessaging::{WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT};
            matches!(wparam.0 as u32, WMSZ_BOTTOM | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT)
        } else {
            matches!(wparam.0 as u32, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT)
        }
        && lparam.0 != 0
    {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: WM_SIZING supplies a writable RECT for the duration of the callback.
            let proposed = unsafe { &mut *(lparam.0 as *mut RECT) };
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            let proposed_height = (proposed.bottom - proposed.top).max(1);
            let (_, outer_height) = quantized_taskbar_outer_height(proposed_height, dpi);
            if docked_top {
                proposed.bottom = proposed.top + outer_height;
            } else {
                proposed.top = proposed.bottom - outer_height;
            }
        }));
        return LRESULT(1);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

fn taskbar_auto_hide_reveal_message() -> Result<u32, &'static str> {
    if let Some(message) = TASKBAR_AUTO_HIDE_REVEAL_MESSAGE.get().copied() {
        return (message != 0)
            .then_some(message)
            .ok_or("taskbar-reveal-message-zero");
    }
    let message = unsafe { RegisterWindowMessageW(w!("SuperDesktop.Taskbar.AutoHideReveal")) };
    if message == 0 {
        return Err("taskbar-reveal-message-register");
    }
    let _ = TASKBAR_AUTO_HIDE_REVEAL_MESSAGE.set(message);
    Ok(TASKBAR_AUTO_HIDE_REVEAL_MESSAGE
        .get()
        .copied()
        .unwrap_or(message))
}

pub fn owned_taskbar_resize_active() -> bool {
    TASKBAR_RESIZE_SESSIONS.with(|sessions| !sessions.borrow().is_empty())
}

pub fn post_owned_taskbar_reveal(
    hwnd_identity: isize,
    client_left: i32,
    client_top: i32,
    client_height: i32,
    edge: TaskbarEdge,
) -> Result<(), String> {
    if hwnd_identity == 0 || client_height <= 2 {
        return Err("taskbar-reveal-hwnd-zero".into());
    }
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("taskbar-reveal-hwnd-retired".into());
        }
        if GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid != GetCurrentProcessId()
        {
            return Err("taskbar-reveal-hwnd-foreign".into());
        }
        let height_and_edge = client_height as u32
            | if edge == TaskbarEdge::Top { REVEAL_DOCKED_TOP } else { 0 };
        let packed = ((u64::from(client_top as u32)) << 32) | u64::from(height_and_edge);
        PostMessageW(
            Some(hwnd),
            taskbar_auto_hide_reveal_message().map_err(str::to_owned)?,
            WPARAM(client_left as usize),
            LPARAM(packed as isize),
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

pub fn set_owned_taskbar_auto_hide_clip(
    hwnd_identity: isize,
    hidden: bool,
) -> Result<bool, String> {
    set_owned_taskbar_edge_clip(hwnd_identity, hidden, TaskbarEdge::Bottom)
}

pub fn set_owned_taskbar_edge_clip(
    hwnd_identity: isize,
    hidden: bool,
    edge: TaskbarEdge,
) -> Result<bool, String> {
    if hwnd_identity == 0 {
        return Err("taskbar-auto-hide-clip-hwnd-zero".into());
    }
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    let mut client = RECT::default();
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid != GetCurrentProcessId()
        {
            return Err("taskbar-auto-hide-clip-hwnd-invalid".into());
        }
        if !hidden {
            return (SetWindowRgn(hwnd, None, true) != 0)
                .then_some(true)
                .ok_or_else(|| "taskbar-auto-hide-clip-clear".into());
        }
        GetClientRect(hwnd, &mut client).map_err(|error| error.to_string())?;
        let height = client.bottom - client.top;
        let width = client.right - client.left;
        if width <= 0 || height <= 2 {
            return Err("taskbar-auto-hide-clip-geometry".into());
        }
        let mut window = RECT::default();
        let mut origin = POINT::default();
        GetWindowRect(hwnd, &mut window).map_err(|error| error.to_string())?;
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return Err("taskbar-auto-hide-clip-origin-unavailable".into());
        }
        // Region coordinates start at the outer window, including the resize frame.
        let left = origin.x - window.left;
        let client_top = origin.y - window.top;
        let strip_top = match edge {
            TaskbarEdge::Bottom => client_top + height - 2,
            TaskbarEdge::Top => client_top,
        };
        let region = CreateRectRgn(left, strip_top, left + width, strip_top + 2);
        if region.is_invalid() {
            return Err("taskbar-auto-hide-clip-region".into());
        }
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ(region.0));
            return Err("taskbar-auto-hide-clip-apply".into());
        }
    }
    Ok(true)
}

/// Resolves the inbox Task Manager from the Windows directory and launches the
/// exact canonical non-reparse file without shell parsing or environment lookup.
pub fn task_manager_path() -> Result<std::path::PathBuf, &'static str> {
    let mut buffer = vec![0_u16; 32_768];
    // SAFETY: Windows copies at most the supplied writable buffer length.
    let length = unsafe { GetWindowsDirectoryW(Some(&mut buffer)) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err("task-manager-windows-directory");
    }
    let windows_directory = std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..length]));
    let expected = windows_directory.join("System32").join("Taskmgr.exe");
    let canonical = expected
        .canonicalize()
        .map_err(|_| "task-manager-canonical")?;
    let canonical_system32 = windows_directory
        .join("System32")
        .canonicalize()
        .map_err(|_| "task-manager-system32")?;
    if canonical.parent() != Some(canonical_system32.as_path()) {
        return Err("task-manager-outside-system32");
    }
    let metadata = std::fs::symlink_metadata(&canonical).map_err(|_| "task-manager-metadata")?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err("task-manager-file-identity");
    }
    Ok(canonical)
}

/// Asks a window to show its own system menu at the pointer, as Shift+right-click
/// on a Windows taskbar button does.
pub fn show_window_system_menu(hwnd_identity: isize) -> Result<(), String> {
    const WM_POPUPSYSTEMMENU: u32 = 0x0313;
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut point = POINT::default();
    // SAFETY: the handle is only tested and posted to; `point` is writable.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("task-window-retired".into());
        }
        GetCursorPos(&mut point).map_err(|error| error.to_string())?;
        // The menu closes on an outside click only for the foreground window.
        if !IsIconic(hwnd).as_bool() {
            let _ = SetForegroundWindow(hwnd);
        }
        let position = ((point.y as u16 as isize) << 16) | point.x as u16 as isize;
        PostMessageW(Some(hwnd), WM_POPUPSYSTEMMENU, Default::default(), LPARAM(position))
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowArrangement {
    Cascade,
    Stacked,
    SideBySide,
}

/// Arranges the given windows inside an area of the screen.
pub fn arrange_windows(
    arrangement: WindowArrangement,
    windows: &[isize],
    (left, top, right, bottom): (i32, i32, i32, i32),
) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        CascadeWindows, MDITILE_HORIZONTAL, MDITILE_VERTICAL, MDITILE_ZORDER, TileWindows,
    };
    let windows = windows
        .iter()
        .map(|&window| HWND(window as *mut c_void))
        .collect::<Vec<_>>();
    if windows.is_empty() {
        return false;
    }
    let area = RECT { left, top, right, bottom };
    let area = Some(&raw const area);
    // SAFETY: the area and the window handles are valid for the duration of the call.
    let arranged = unsafe {
        match arrangement {
            WindowArrangement::Cascade => CascadeWindows(None, MDITILE_ZORDER, area, Some(&windows)),
            WindowArrangement::Stacked => TileWindows(None, MDITILE_HORIZONTAL, area, Some(&windows)),
            WindowArrangement::SideBySide => TileWindows(None, MDITILE_VERTICAL, area, Some(&windows)),
        }
    };
    arranged != 0
}

pub fn launch_task_manager() -> Result<u32, &'static str> {
    let canonical = task_manager_path()?;
    let child = Command::new(&canonical)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "task-manager-spawn")?;
    Ok(child.id())
}

pub fn set_owned_taskbar_resizable(hwnd_identity: isize, resizable: bool) -> Result<bool, String> {
    set_owned_taskbar_dock(hwnd_identity, resizable, TaskbarEdge::Bottom)
}

pub fn set_owned_taskbar_dock(
    hwnd_identity: isize,
    resizable: bool,
    edge: TaskbarEdge,
) -> Result<bool, String> {
    if hwnd_identity == 0 {
        return Err("taskbar-resize-hwnd-zero".into());
    }
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let _ = taskbar_auto_hide_reveal_message().map_err(str::to_owned)?;
    let mut owner_pid = 0;
    // SAFETY: all mutation follows liveness and current-process ownership checks.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("taskbar-resize-hwnd-invalid".into());
        }
        if GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid != GetCurrentProcessId()
        {
            return Err("taskbar-resize-hwnd-foreign".into());
        }
        if !SetWindowSubclass(
            hwnd,
            Some(taskbar_resize_subclass_proc),
            TASKBAR_RESIZE_SUBCLASS_ID,
            usize::from(!resizable) * TASKBAR_LOCKED
                | usize::from(edge == TaskbarEdge::Top) * TASKBAR_DOCKED_TOP,
        )
        .as_bool()
        {
            return Err("taskbar-resize-subclass-install".into());
        }
        let before = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let thick_frame = WS_THICKFRAME.0 as isize;
        let after = if resizable {
            before | thick_frame
        } else {
            before & !thick_frame
        };
        if before == after {
            return Ok(false);
        }
        SetWindowLongPtrW(hwnd, GWL_STYLE, after);
        if GetWindowLongPtrW(hwnd, GWL_STYLE) != after {
            return Err("taskbar-resize-style-not-observed".into());
        }
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(true)
}

/// The window in front when it belongs to another program; `None` while one
/// of this program's own windows (or nothing) is in front.
pub fn foreground_window_of_another_program() -> Option<isize> {
    // SAFETY: both calls only read the current foreground window and its owner.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut owner_pid = 0;
        (!hwnd.is_invalid()
            && GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) != 0
            && owner_pid != GetCurrentProcessId())
        .then_some(hwnd.0 as isize)
    }
}

pub fn physical_cursor_position() -> Result<(i32, i32), String> {
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes one initialized POINT and mutates no window.
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        Ok((point.x, point.y))
    } else {
        Err("taskbar-cursor-unavailable".into())
    }
}

pub fn owned_window_client_rect(hwnd_identity: isize) -> Result<(i32, i32, i32, i32), String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: getters use local output storage and only read a live owned window.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("taskbar-endpoint-retired".into());
        }
        if GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid != GetCurrentProcessId()
        {
            return Err("taskbar-endpoint-foreign".into());
        }
        GetClientRect(hwnd, &mut client).map_err(|error| error.to_string())?;
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return Err("taskbar-endpoint-origin-unavailable".into());
        }
    }
    Ok((origin.x, origin.y, client.right - client.left, client.bottom - client.top))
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

#[derive(Clone, Debug, Eq, PartialEq)]
enum MinimizedShelfEpisode {
    Shelved(OwnedTaskWindow),
    Failed,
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

fn minimized_shelf_eligible(window: &OwnedTaskWindow) -> bool {
    window.visible
        && window.minimized
        && !window.tool_window
        && !window.cloaked
        && !window.owned_transient
}

pub fn shelve_minimized_window_to_owned_identity(
    hwnd_identity: isize,
    process_id: u32,
    window_identity: &str,
) -> Result<MinimizedShelfOutcome, String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let Some(observed) = snapshot_one(hwnd) else {
        return Ok(MinimizedShelfOutcome::NoLongerEligible);
    };
    if observed.process_id != process_id
        || observed.window_identity != window_identity
        || !minimized_shelf_eligible(&observed)
    {
        return Ok(MinimizedShelfOutcome::NoLongerEligible);
    }
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .map_err(|error| format!("minimized shelf placement query failed: {error}"))?;
    placement.flags |= WPF_SETMINPOSITION;
    placement.ptMinPosition = POINT {
        x: unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) }.saturating_sub(4_096),
        y: unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) }.saturating_sub(4_096),
    };
    unsafe { SetWindowPlacement(hwnd, &placement) }
        .map_err(|error| format!("minimized shelf placement failed: {error}"))?;
    Ok(MinimizedShelfOutcome::Shelved)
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedShellHookEvent {
    pub code: u32,
    pub hwnd_identity: isize,
}

pub fn invoke_shell_hook_callback(
    fence: &CallbackFence,
    code: u32,
    hwnd_identity: isize,
) -> CallbackResult<OwnedShellHookEvent> {
    fence.invoke(|| OwnedShellHookEvent {
        code,
        hwnd_identity,
    })
}

unsafe extern "system" fn enum_callback(hwnd: HWND, parameter: LPARAM) -> BOOL {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: pointer is supplied by the synchronous snapshot_task_windows call.
        let output = unsafe { &mut *(parameter.0 as *mut Vec<OwnedTaskWindow>) };
        if let Some(window) = snapshot_one(hwnd) {
            output.push(window)
        }
    }));
    if outcome.is_err() {
        // EnumWindows reports the callback's error when it stops enumeration.
        unsafe { SetLastError(ERROR_OPERATION_ABORTED) };
    }
    BOOL(i32::from(outcome.is_ok()))
}

pub fn snapshot_task_windows() -> Result<Vec<OwnedTaskWindow>, String> {
    let mut windows = enumerate_task_windows()?;
    windows.sort_by(|a, b| a.window_identity.cmp(&b.window_identity));
    Ok(windows)
}

/// Keeps the native enumeration order for window switching.
pub fn enumerate_task_windows() -> Result<Vec<OwnedTaskWindow>, String> {
    let mut windows: Vec<OwnedTaskWindow> = Vec::new();
    // SAFETY: callback and output pointer live for this synchronous enumeration.
    let enumerated = unsafe {
        SetLastError(ERROR_SUCCESS);
        EnumWindows(
            Some(enum_callback),
            LPARAM((&mut windows as *mut Vec<OwnedTaskWindow>) as isize),
        )
    };
    if let Err(error) = enumerated {
        // An empty desktop can return false without setting a Win32 error.
        if error.code().0 != 0 || !windows.is_empty() {
            return Err(error.to_string());
        }
    }
    Ok(windows)
}

pub fn task_window_monitor_name(hwnd_identity: isize) -> Option<String> {
    use super::monitor_dpi_start::{monitor_device_name, monitor_info};

    let hwnd = HWND(hwnd_identity as *mut c_void);
    // SAFETY: this read-only query makes no visibility or placement changes.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() {
        return None;
    }
    monitor_device_name(&monitor_info(monitor)?)
}

const TASK_WINDOW_EVENT_CAPACITY: usize = 256;
const TASK_WINDOW_RECONCILE_INTERVAL: Duration = Duration::from_secs(10);
const TASK_WINDOW_FALLBACK_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default)]
struct TaskWindowEvents {
    dirty: BTreeSet<isize>,
    monitor_dirty: BTreeSet<isize>,
    foreground: bool,
    fullscreen_geometry: bool,
    rescan: bool,
}

impl TaskWindowEvents {
    fn mark_window(&mut self, hwnd: isize) {
        if !self.rescan {
            self.dirty.insert(hwnd);
            if self.dirty.len() > TASK_WINDOW_EVENT_CAPACITY {
                self.dirty.clear();
                self.rescan = true;
            }
        }
    }

    fn mark_monitor_window(&mut self, hwnd: isize) {
        if !self.rescan {
            self.monitor_dirty.insert(hwnd);
            if self.monitor_dirty.len() > TASK_WINDOW_EVENT_CAPACITY {
                self.monitor_dirty.clear();
                self.rescan = true;
            }
        }
    }
}

thread_local! {
    static TASK_WINDOW_EVENTS: RefCell<Option<TaskWindowEvents>> = const { RefCell::new(None) };
    static TASKBAR_REFRESH_WAKE: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    static TRACK_TASK_WINDOW_MONITORS: Cell<bool> = const { Cell::new(false) };
}

/// Wakes the taskbar's owner from the Windows UI thread.
pub fn request_taskbar_refresh() {
    let _ = TASKBAR_REFRESH_WAKE.try_with(|wake| {
        if let Some(wake) = wake.borrow().as_ref() {
            wake();
        }
    });
}

unsafe extern "system" fn task_window_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let recorded = TASK_WINDOW_EVENTS.try_with(|events| {
            let Ok(mut events) = events.try_borrow_mut() else {
                return false;
            };
            let Some(events) = events.as_mut() else {
                return false;
            };
            match event {
                EVENT_SYSTEM_DESKTOPSWITCH => events.rescan = true,
                EVENT_SYSTEM_FOREGROUND => events.foreground = true,
                EVENT_OBJECT_PARENTCHANGE
                    if object == OBJID_WINDOW.0 && child == 0 && !hwnd.is_invalid() =>
                {
                    events.mark_window(hwnd.0 as isize);
                }
                EVENT_OBJECT_LOCATIONCHANGE
                    if object == OBJID_WINDOW.0 && child == 0 && !hwnd.is_invalid() =>
                {
                    let foreground = hwnd == unsafe { GetForegroundWindow() };
                    if foreground {
                        events.fullscreen_geometry = true;
                    }
                    if TRACK_TASK_WINDOW_MONITORS.get()
                        && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
                    {
                        events.mark_monitor_window(hwnd.0 as isize);
                    } else if !foreground {
                        return false;
                    }
                }
                EVENT_OBJECT_CREATE
                | EVENT_OBJECT_DESTROY
                | EVENT_OBJECT_SHOW
                | EVENT_OBJECT_HIDE
                | EVENT_OBJECT_STATECHANGE
                | EVENT_OBJECT_NAMECHANGE
                | EVENT_OBJECT_CLOAKED
                | EVENT_OBJECT_UNCLOAKED
                | EVENT_SYSTEM_MINIMIZESTART
                | EVENT_SYSTEM_MINIMIZEEND
                    if !hwnd.is_invalid() && object == OBJID_WINDOW.0 && child == 0 =>
                {
                    // OBJID_WINDOW also describes native control HWNDs. The
                    // inventory only reads top-level windows, so control
                    // activity should not wake the consumer.
                    if unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_CHILD.0 != 0 {
                        return false;
                    }
                    // A retired HWND has no readable style and still needs
                    // to reach the consumer for removal.
                    events.mark_window(hwnd.0 as isize);
                }
                _ => return false,
            }
            true
        });
        if matches!(recorded, Ok(true)) {
            request_taskbar_refresh();
        }
    }));
}

/// Tracks top-level changes on the owning Windows message-loop thread.
pub struct TaskWindowInventory {
    hooks: Vec<HWINEVENTHOOK>,
    owns_events: bool,
    windows: BTreeMap<isize, OwnedTaskWindow>,
    monitor_names: BTreeMap<isize, String>,
    track_monitors: bool,
    reconcile_at: Instant,
    fullscreen_monitor: Option<FullscreenMonitor>,
    fullscreen_location_hook: bool,
    fullscreen_check_at: Instant,
    _thread: PhantomData<Rc<()>>,
}

impl TaskWindowInventory {
    pub fn set_monitor_tracking(&mut self, enabled: bool, now: Instant) {
        if self.track_monitors == enabled {
            return;
        }
        self.track_monitors = enabled;
        if !self.hooks.is_empty() {
            TRACK_TASK_WINDOW_MONITORS.set(enabled);
        }
        self.invalidate(now);
    }

    pub fn monitor_name(&self, hwnd_identity: isize) -> Option<&str> {
        self.monitor_names.get(&hwnd_identity).map(String::as_str)
    }

    pub fn invalidate(&mut self, now: Instant) {
        self.reconcile_at = now;
    }

    fn fullscreen_recheck_due(&self, now: Instant) -> bool {
        // Revalidate a hidden taskbar even if a foreground or desktop switch
        // notification was missed. Healthy hooks still drive normal idle checks.
        self.fullscreen_fallback_deadline().is_some_and(|deadline| now >= deadline)
    }

    fn fullscreen_fallback_deadline(&self) -> Option<Instant> {
        (!self.fullscreen_location_hook || self.fullscreen_monitor.is_some())
            .then_some(self.fullscreen_check_at)
    }

    pub fn next_refresh_deadline(&self) -> Instant {
        self.fullscreen_fallback_deadline()
            .map_or(self.reconcile_at, |deadline| self.reconcile_at.min(deadline))
    }

    pub fn subscribe() -> Self {
        Self::subscribe_inner(None)
    }

    /// Wakes the owner when a window or taskbar display notification queues a change.
    pub fn subscribe_with_wake(wake: impl Fn() + 'static) -> Self {
        Self::subscribe_inner(Some(Box::new(wake)))
    }

    fn subscribe_inner(wake: Option<Box<dyn Fn()>>) -> Self {
        let mut inventory = Self {
            hooks: Vec::new(),
            owns_events: false,
            windows: BTreeMap::new(),
            monitor_names: BTreeMap::new(),
            track_monitors: false,
            reconcile_at: Instant::now(),
            fullscreen_monitor: None,
            fullscreen_location_hook: false,
            fullscreen_check_at: Instant::now(),
            _thread: PhantomData,
        };
        let owns_events = TASK_WINDOW_EVENTS.with(|events| {
            let mut events = events.borrow_mut();
            if events.is_some() {
                return false;
            }
            *events = Some(TaskWindowEvents::default());
            true
        });
        if owns_events {
            inventory.owns_events = true;
            TASKBAR_REFRESH_WAKE.with(|slot| *slot.borrow_mut() = wake);
            for (first, last) in [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                (EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH),
                (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_STATECHANGE, EVENT_OBJECT_NAMECHANGE),
                (EVENT_OBJECT_PARENTCHANGE, EVENT_OBJECT_PARENTCHANGE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ] {
                // SAFETY: this thread owns the message loop and unregisters each
                // hook. The callback only records bounded numeric identifiers.
                let hook = unsafe {
                    SetWinEventHook(
                        first,
                        last,
                        None,
                        Some(task_window_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                if hook.is_invalid() {
                    inventory.remove_window_hooks();
                    break;
                }
                inventory.hooks.push(hook);
            }
            if !inventory.hooks.is_empty() {
                let hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_LOCATIONCHANGE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        None,
                        Some(task_window_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                if !hook.is_invalid() {
                    inventory.hooks.push(hook);
                    inventory.fullscreen_location_hook = true;
                }
            }
        }
        inventory
    }

    pub fn refresh(&mut self, now: Instant) -> Result<bool, String> {
        let events = if self.hooks.is_empty() {
            TaskWindowEvents::default()
        } else {
            TASK_WINDOW_EVENTS.with(|events| {
                events
                    .borrow_mut()
                    .as_mut()
                    .map(std::mem::take)
                    .unwrap_or_default()
            })
        };
        let rescan = events.rescan || now >= self.reconcile_at;
        if rescan
            || events.foreground
            || events.fullscreen_geometry
            || self.fullscreen_recheck_due(now)
            || (!events.dirty.is_empty()
                && events
                    .dirty
                    .contains(&(unsafe { GetForegroundWindow() }.0 as isize)))
        {
            self.fullscreen_monitor = read_foreground_fullscreen_monitor();
            self.fullscreen_check_at = now + TASK_WINDOW_FALLBACK_INTERVAL;
        }
        if rescan {
            self.reconcile_at = now
                + if self.hooks.is_empty() || (self.track_monitors && !self.fullscreen_location_hook)
                {
                    TASK_WINDOW_FALLBACK_INTERVAL
                } else {
                    TASK_WINDOW_RECONCILE_INTERVAL
                };
            let windows: BTreeMap<_, _> = snapshot_task_windows()
                .inspect_err(|_| {
                    self.reconcile_at = now + TASK_WINDOW_FALLBACK_INTERVAL;
                })?
                .into_iter()
                .map(|window| (window.hwnd_identity, window))
                .collect();
            let monitor_names = if self.track_monitors {
                windows
                    .keys()
                    .filter_map(|&hwnd| task_window_monitor_name(hwnd).map(|name| (hwnd, name)))
                    .collect()
            } else {
                BTreeMap::new()
            };
            let changed = self.windows != windows || self.monitor_names != monitor_names;
            self.monitor_names = monitor_names;
            self.windows = windows;
            return Ok(changed);
        }

        let mut changed = false;
        let mut monitor_dirty = events.monitor_dirty;
        if self.track_monitors {
            monitor_dirty.extend(events.dirty.iter().copied());
        }
        for identity in events.dirty {
            let hwnd = HWND(identity as _);
            // SAFETY: observation-only style lookup for an event HWND.
            let top_level = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_CHILD.0 == 0;
            if let Some(window) = top_level.then(|| snapshot_one(hwnd)).flatten() {
                if self.windows.get(&identity) != Some(&window) {
                    self.windows.insert(identity, window);
                    changed = true;
                }
            } else {
                changed |= self.windows.remove(&identity).is_some();
            }
        }
        if changed || events.foreground {
            // SAFETY: observation-only query for the current desktop foreground.
            let foreground = unsafe { GetForegroundWindow() }.0 as isize;
            for window in self.windows.values_mut() {
                let active = window.hwnd_identity == foreground;
                changed |= window.foreground != active;
                window.foreground = active;
            }
        }
        if self.track_monitors {
            for identity in monitor_dirty {
                let monitor = self
                    .windows
                    .contains_key(&identity)
                    .then(|| task_window_monitor_name(identity))
                    .flatten();
                if self.monitor_name(identity) != monitor.as_deref() {
                    changed = true;
                    if let Some(monitor) = monitor {
                        self.monitor_names.insert(identity, monitor);
                    } else {
                        self.monitor_names.remove(&identity);
                    }
                }
            }
        }
        Ok(changed)
    }

    pub fn windows(&self) -> Vec<OwnedTaskWindow> {
        let mut windows = self.windows.values().cloned().collect::<Vec<_>>();
        windows.sort_by(|a, b| a.window_identity.cmp(&b.window_identity));
        windows
    }

    pub const fn fullscreen_monitor(&self) -> Option<FullscreenMonitor> {
        self.fullscreen_monitor
    }

    fn remove_window_hooks(&mut self) {
        for hook in self.hooks.drain(..) {
            // SAFETY: the registration and removal run on the same thread.
            let _ = unsafe { UnhookWinEvent(hook) };
        }
    }
}

impl Drop for TaskWindowInventory {
    fn drop(&mut self) {
        if self.owns_events {
            self.remove_window_hooks();
            let _ = TASK_WINDOW_EVENTS.try_with(|events| *events.borrow_mut() = None);
            let _ = TASKBAR_REFRESH_WAKE.try_with(|wake| *wake.borrow_mut() = None);
            let _ = TRACK_TASK_WINDOW_MONITORS.try_with(|tracking| tracking.set(false));
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FullscreenMonitor(isize);

fn covers_fullscreen_monitor(frame: RECT, monitor: RECT, style: u32) -> bool {
    // A maximized window with a normal caption can cover the work area while
    // the taskbar is auto-hidden. It should still behave like a normal window.
    style & WS_CAPTION.0 != WS_CAPTION.0
        && monitor.right > monitor.left
        && monitor.bottom > monitor.top
        && frame.left <= monitor.left
        && frame.top <= monitor.top
        && frame.right >= monitor.right
        && frame.bottom >= monitor.bottom
}

fn read_foreground_fullscreen_monitor() -> Option<FullscreenMonitor> {
    // Screen rectangles are physical pixels on the per-monitor-aware shell thread.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid()
            || hwnd == GetDesktopWindow()
            || hwnd == GetShellWindow()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return None;
        }
        let mut owner_pid = 0;
        if GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid == GetCurrentProcessId()
            || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
        {
            return None;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let mut frame = RECT::default();
        let result = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        );
        if result < 0 {
            GetWindowRect(hwnd, &mut frame).ok()?;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        (covers_fullscreen_monitor(frame, info.rcMonitor, style) && !window_is_cloaked(hwnd))
            .then_some(FullscreenMonitor(monitor.0 as isize))
    }
}

fn window_is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0_u32;
    // SAFETY: DWM writes one u32 attribute for this observation-only HWND.
    let result = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    result == 0 && cloaked != 0
}

fn taskbar_is_suppressed(hwnd_identity: isize) -> bool {
    SUPPRESSED_TASKBARS.with(|taskbars| taskbars.borrow().contains(&hwnd_identity))
}

/// Hides an owned taskbar while its display is disconnected or covered by the
/// foreground fullscreen window. Visibility changes preserve placement and z-order.
pub fn reconcile_owned_taskbar_visibility(
    hwnd_identity: isize,
    monitor_attached: bool,
    fullscreen_monitor: Option<FullscreenMonitor>,
) -> Result<Option<bool>, String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    // SAFETY: visibility may change only for a live taskbar owned by this process.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || GetWindowThreadProcessId(hwnd, Some(&mut owner_pid)) == 0
            || owner_pid != GetCurrentProcessId()
        {
            return Err("taskbar-visibility-hwnd-invalid-or-foreign".into());
        }
        let hidden = !monitor_attached
            || fullscreen_monitor.is_some_and(|monitor| {
                MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).0 as isize == monitor.0
            });
        let was_hidden = taskbar_is_suppressed(hwnd_identity);
        if hidden == was_hidden && (!hidden || !IsWindowVisible(hwnd).as_bool()) {
            return Ok(None);
        }
        let visibility = if hidden {
            SWP_HIDEWINDOW
        } else {
            SWP_SHOWWINDOW
        };
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            visibility | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        )
        .map_err(|error| error.to_string())?;
        SUPPRESSED_TASKBARS.with(|taskbars| {
            if hidden {
                taskbars.borrow_mut().insert(hwnd_identity);
            } else {
                taskbars.borrow_mut().remove(&hwnd_identity);
            }
        });
        Ok(Some(hidden))
    }
}

pub fn cursor_root_window() -> Result<isize, String> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.map_err(|error| error.to_string())?;
    let window = unsafe { WindowFromPoint(point) };
    if window.0.is_null() {
        return Ok(0);
    }
    let root = unsafe { GetAncestor(window, GA_ROOT) };
    Ok(if root.0.is_null() {
        window.0 as isize
    } else {
        root.0 as isize
    })
}

fn snapshot_one(hwnd: HWND) -> Option<OwnedTaskWindow> {
    let mut process_id = 0;
    // SAFETY: observation-only queries on an HWND supplied by EnumWindows.
    if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) } == 0 || process_id == 0 {
        return None;
    }
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    let mut buffer = vec![0_u16; (length.max(0) as usize) + 1];
    let read = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    let title = String::from_utf16_lossy(&buffer[..read.max(0) as usize]);
    let application_identity =
        process_image(process_id).unwrap_or_else(|| format!("pid:{process_id}"));
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.ok();
    let hwnd_identity = hwnd.0 as isize;
    Some(OwnedTaskWindow {
        hwnd_identity,
        process_id,
        window_identity: format!("win:{process_id}:{:X}", hwnd_identity as usize),
        application_identity,
        title,
        visible,
        tool_window: ex_style & WS_EX_TOOLWINDOW.0 != 0,
        cloaked: window_is_cloaked(hwnd),
        owned_transient: owner.is_some_and(|owner| !owner.is_invalid()),
        minimized: unsafe { IsIconic(hwnd).as_bool() },
        foreground: unsafe { GetForegroundWindow() } == hwnd,
    })
}

fn process_image(process_id: u32) -> Option<String> {
    // SAFETY: query-only process handle, closed exactly once below.
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut buffer = vec![0_u16; 1024];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    let _ = unsafe { CloseHandle(process) };
    result.ok()?;
    Some(String::from_utf16_lossy(&buffer[..length as usize]).to_ascii_lowercase())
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

/// Applies the non-activating topmost taskbar style to a GPUI-owned HWND and
/// shows it at the caller's DPI-adjusted monitor rectangle.
pub fn configure_and_show_taskbar_window(
    hwnd_identity: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    let (insert_after, flags) = if taskbar_is_suppressed(hwnd_identity) {
        (None, SWP_NOACTIVATE | SWP_NOZORDER)
    } else {
        (Some(HWND_TOPMOST), SWP_NOACTIVATE | SWP_SHOWWINDOW)
    };
    // SAFETY: style and position changes are admitted only for a live HWND
    // owned by this process; ownership and destruction stay with GPUI.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("taskbar-hwnd-invalid".into());
        }
        GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
        if owner_pid != GetCurrentProcessId() {
            return Err("taskbar-hwnd-foreign".into());
        }
        let existing = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            existing | (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 as isize,
        );
        let corner_preference = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_preference as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        let border_color = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_color as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        SetWindowPos(hwnd, insert_after, left, top, width, height, flags)
            .map_err(|error| error.to_string())?;

        // SetWindowPos consumes outer-window bounds. GPUI's popup still has
        // DPI-dependent non-client frame insets, while the shell contract is
        // expressed in client coordinates. Measure the live frame and make a
        // second placement so the rendered taskbar exactly owns the requested
        // monitor edge without clipping the status region.
        let mut window_rect = RECT::default();
        let mut client_rect = RECT::default();
        GetWindowRect(hwnd, &mut window_rect).map_err(|error| error.to_string())?;
        GetClientRect(hwnd, &mut client_rect).map_err(|error| error.to_string())?;
        let mut client_origin = POINT::default();
        if !ClientToScreen(hwnd, &mut client_origin).as_bool() {
            return Err("taskbar-client-origin-unavailable".into());
        }
        let frame_left = client_origin.x - window_rect.left;
        let frame_top = client_origin.y - window_rect.top;
        let client_width = client_rect.right - client_rect.left;
        let client_height = client_rect.bottom - client_rect.top;
        let frame_width = (window_rect.right - window_rect.left) - client_width;
        let frame_height = (window_rect.bottom - window_rect.top) - client_height;
        SetWindowPos(
            hwnd,
            insert_after,
            left - frame_left,
            top - frame_top,
            width + frame_width,
            height + frame_height,
            flags,
        )
        .map_err(|error| error.to_string())?;

        for _ in 0..3 {
            let mut final_window = RECT::default();
            let mut final_client = RECT::default();
            let mut final_origin = POINT::default();
            GetWindowRect(hwnd, &mut final_window).map_err(|error| error.to_string())?;
            GetClientRect(hwnd, &mut final_client).map_err(|error| error.to_string())?;
            if !ClientToScreen(hwnd, &mut final_origin).as_bool() {
                return Err("taskbar-final-client-origin-unavailable".into());
            }
            let final_client_width = final_client.right - final_client.left;
            let final_client_height = final_client.bottom - final_client.top;
            let delta_x = left - final_origin.x;
            let delta_y = top - final_origin.y;
            let delta_width = width - final_client_width;
            let delta_height = height - final_client_height;
            if delta_x == 0 && delta_y == 0 && delta_width == 0 && delta_height == 0 {
                break;
            }
            SetWindowPos(
                hwnd,
                insert_after,
                final_window.left + delta_x,
                final_window.top + delta_y,
                final_window.right - final_window.left + delta_width,
                final_window.bottom - final_window.top + delta_height,
                flags,
            )
            .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub fn configure_and_show_popup_window(
    hwnd_identity: isize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    if hwnd_identity == 0 || width <= 0 || height <= 0 {
        return Err("popup-window-invalid-geometry".into());
    }
    let hwnd = HWND(hwnd_identity as *mut c_void);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("popup-window-retired".into());
    }
    // SAFETY: applies validated outer-window geometry to the caller-owned live popup.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            left,
            top,
            width,
            height,
            SWP_SHOWWINDOW,
        )
    }
    .map_err(|error| error.to_string())
}

/// Promotes a live popup owned by this process into the topmost band without
/// moving, resizing, showing, or activating it.
pub fn promote_owned_popup_topmost(hwnd_identity: isize) -> Result<(), String> {
    if hwnd_identity == 0 {
        return Err("popup-window-invalid".into());
    }
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let mut owner_pid = 0;
    // SAFETY: the z-order mutation is admitted only for a currently live HWND
    // owned by this process. GPUI retains ownership and destruction authority.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("popup-window-retired".into());
        }
        GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
        if owner_pid != GetCurrentProcessId() {
            return Err("popup-window-foreign".into());
        }
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .map_err(|error| error.to_string())
}

pub fn apply_window_action(hwnd_identity: isize, action: WindowAction) -> Result<(), String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    // SAFETY: mutation is admitted only for a currently valid top-level HWND.
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("task-window-retired".into());
    }
    match action {
        WindowAction::Minimize => {
            let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            Ok(())
        }
        WindowAction::Maximize => {
            let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            Ok(())
        }
        WindowAction::Activate => bring_to_foreground(hwnd)
            .then_some(())
            .ok_or_else(|| "task-window-foreground-denied".into()),
        WindowAction::Restore => show_with_saved_placement(hwnd),
        WindowAction::RestoreAndActivate => {
            show_with_saved_placement(hwnd)?;
            bring_to_foreground(hwnd)
                .then_some(())
                .ok_or_else(|| "task-window-foreground-denied".into())
        }
        WindowAction::Close => {
            unsafe { PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default()) }
                .map_err(|e| e.to_string())
        }
    }
}

/// Puts a window in front of every other one and gives it the keyboard.
///
/// Windows refuses a plain request in several situations, for instance while
/// another program holds the foreground lock, so this falls back to joining the
/// input queue of the window currently in front, which is allowed to hand over.
fn bring_to_foreground(hwnd: HWND) -> bool {
    use windows::Win32::{
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::WindowsAndMessaging::{BringWindowToTop, GetLastActivePopup, SwitchToThisWindow},
    };
    // SAFETY: every call takes handles that were just read from Windows and
    // tolerates a window that closed in the meantime.
    unsafe {
        // A program showing a dialog expects the dialog, not its owner, in front.
        let popup = GetLastActivePopup(hwnd);
        let target = if !popup.is_invalid() && IsWindowVisible(popup).as_bool() {
            popup
        } else {
            hwnd
        };
        let in_front = |target: HWND| GetForegroundWindow() == target;
        if SetForegroundWindow(target).as_bool() && in_front(target) {
            return true;
        }
        let current = GetCurrentThreadId();
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let attached = front != 0 && front != current && AttachThreadInput(current, front, true).as_bool();
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        if attached {
            let _ = AttachThreadInput(current, front, false);
        }
        if in_front(target) {
            return true;
        }
        SwitchToThisWindow(target, true);
        in_front(target)
    }
}

fn show_with_saved_placement(hwnd: HWND) -> Result<(), String> {
    // A second show command can undo the maximized state restored by SW_RESTORE.
    let command = if unsafe { IsIconic(hwnd).as_bool() } {
        SW_RESTORE
    } else if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        SW_SHOWNA
    } else {
        return Ok(());
    };
    unsafe { ShowWindowAsync(hwnd, command) }
        .ok()
        .map_err(|error| error.to_string())
}

pub fn apply_window_action_to_owned_identity(
    hwnd_identity: isize,
    process_id: u32,
    window_identity: &str,
    action: WindowAction,
) -> Result<(), String> {
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let observed = snapshot_one(hwnd).ok_or("task-window-retired")?;
    if observed.process_id != process_id || observed.window_identity != window_identity {
        return Err("task-window-identity-mismatch".into());
    }
    apply_window_action(hwnd_identity, action)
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

fn switchable_task_window(window_identity: &str) -> Result<OwnedTaskWindow, String> {
    let (pid, handle) = window_identity
        .strip_prefix("win:")
        .and_then(|identity| identity.split_once(':'))
        .ok_or("invalid-task-window-identity")?;
    let pid = pid.parse::<u32>().map_err(|_| "invalid-task-window-identity")?;
    let hwnd_identity = usize::from_str_radix(handle, 16)
        .map_err(|_| "invalid-task-window-identity")? as isize;
    let hwnd = HWND(hwnd_identity as *mut c_void);
    let window = snapshot_one(hwnd).ok_or("task-window-retired")?;
    if window.process_id != pid || window.window_identity != window_identity {
        return Err("task-window-identity-mismatch".into());
    }
    if !window.is_switchable() {
        return Err("task-window-no-longer-eligible".into());
    }
    Ok(window)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_requires_the_monitor_edges_and_ignores_captioned_windows() {
        let monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert!(covers_fullscreen_monitor(monitor, monitor, 0));
        assert!(!covers_fullscreen_monitor(monitor, monitor, WS_CAPTION.0));
        assert!(!covers_fullscreen_monitor(
            RECT {
                bottom: 1040,
                ..monitor
            },
            monitor,
            0
        ));
        assert!(!covers_fullscreen_monitor(
            RECT {
                left: 0,
                right: 1920,
                ..monitor
            },
            monitor,
            0
        ));
    }

    #[test]
    fn fullscreen_rechecks_only_while_suppressed_or_without_a_location_hook() {
        let mut inventory = TaskWindowInventory::subscribe();
        let now = Instant::now();
        inventory.fullscreen_check_at = now + TASK_WINDOW_FALLBACK_INTERVAL;
        let due = inventory.fullscreen_check_at;
        inventory.reconcile_at = now + TASK_WINDOW_RECONCILE_INTERVAL;
        inventory.fullscreen_location_hook = true;
        assert!(!inventory.fullscreen_recheck_due(due));
        assert_eq!(inventory.next_refresh_deadline(), inventory.reconcile_at);
        inventory.fullscreen_monitor = Some(FullscreenMonitor(1));
        assert!(!inventory.fullscreen_recheck_due(now));
        assert!(inventory.fullscreen_recheck_due(due));
        assert_eq!(inventory.next_refresh_deadline(), due);
        inventory.fullscreen_monitor = None;
        assert!(!inventory.fullscreen_recheck_due(due));
        inventory.fullscreen_location_hook = false;
        assert!(inventory.fullscreen_recheck_due(due));
        assert_eq!(inventory.next_refresh_deadline(), due);
        inventory.invalidate(now);
        assert_eq!(inventory.next_refresh_deadline(), now);
    }

    #[test]
    fn owned_taskbar_visibility_preserves_bounds_and_monitor_scope() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("SuperDesktop fullscreen z-order test"),
                WS_POPUP,
                40,
                40,
                160,
                40,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create native taskbar fixture");
        let raw = hwnd.0 as isize;
        set_owned_taskbar_resizable(raw, false).expect("register taskbar subclass");
        configure_and_show_taskbar_window(raw, 40, 40, 160, 40)
            .expect("position the non-activating taskbar fixture");
        let bounds = || {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut rect) }.unwrap();
            rect
        };
        let visible = || unsafe { IsWindowVisible(hwnd) }.as_bool();
        let original = bounds();
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, true, Some(FullscreenMonitor(-1))).unwrap(),
            None
        );
        assert!(visible());
        let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) };
        assert!(!monitor.is_invalid());
        let covered = Some(FullscreenMonitor(monitor.0 as isize));
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, true, covered).unwrap(),
            Some(true)
        );
        assert!(!visible());
        assert_eq!(bounds(), original);
        configure_and_show_taskbar_window(raw, 40, 40, 160, 40).unwrap();
        assert!(!visible());
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, false, None).unwrap(),
            None
        );
        assert!(!visible());
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, true, covered).unwrap(),
            None
        );
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, true, None).unwrap(),
            Some(false)
        );
        assert!(visible());
        assert_eq!(bounds(), original);
        let foreground = unsafe { GetForegroundWindow() };
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, false, None).unwrap(),
            Some(true)
        );
        assert!(!visible());
        assert_eq!(bounds(), original);
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .unwrap();
        assert!(visible());
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, false, None).unwrap(),
            Some(true)
        );
        move_owned_taskbar_client(raw, 70, 80, 150, 45).unwrap();
        assert!(!visible());
        let new_bounds = bounds();
        assert_ne!(new_bounds, original);
        assert_eq!(
            reconcile_owned_taskbar_visibility(raw, true, None).unwrap(),
            Some(false)
        );
        assert!(visible());
        assert_eq!(bounds(), new_bounds);
        assert_eq!(unsafe { GetForegroundWindow() }, foreground);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
    use crate::common::ffi_boundary::CallbackFence;
    #[test]
    fn shell_hook_callback_is_owned_and_no_unwind() {
        let fence = CallbackFence::default();
        let event = invoke_shell_hook_callback(&fence, 1, 42);
        assert!(matches!(
            event,
            CallbackResult::Returned(OwnedShellHookEvent {
                code: 1,
                hwnd_identity: 42
            })
        ))
    }

    #[test]
    fn owned_taskbar_coalesces_display_work_area_and_resume_messages() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, WS_POPUP,
        };

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("SuperDesktop topology event fixture"),
                WS_POPUP,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create a private taskbar HWND");
        let wakes = Rc::new(Cell::new(0));
        let display_wakes = Rc::clone(&wakes);
        let mut inventory = TaskWindowInventory::subscribe_with_wake(move || {
            display_wakes.set(display_wakes.get() + 1);
        });
        assert!(!inventory.hooks.is_empty());
        set_owned_taskbar_resizable(hwnd.0 as isize, false).expect("install production subclass");
        let _ = take_owned_taskbar_display_events();
        let _ = super::super::appearance::take_system_appearance_change();
        let send = |message, value| {
            unsafe { SendMessageW(hwnd, message, Some(WPARAM(value)), Some(LPARAM(0))) };
        };

        send(WM_SETTINGCHANGE, 0);
        send(WM_SYSCOLORCHANGE, 0);
        assert!(super::super::appearance::take_system_appearance_change());
        assert!(!super::super::appearance::take_system_appearance_change());
        assert_eq!(wakes.replace(0), 1);
        assert_eq!(
            take_owned_taskbar_display_events(),
            TaskbarDisplayEvents::default()
        );
        send(WM_SETTINGCHANGE, SPI_SETWORKAREA.0 as usize);
        assert_eq!(wakes.get(), 1);
        assert!(!super::super::appearance::take_system_appearance_change());
        assert_eq!(
            take_owned_taskbar_display_events(),
            TaskbarDisplayEvents {
                geometry_changed: true,
                resumed: false,
                clock_changed: false,
            }
        );
        send(WM_DISPLAYCHANGE, 32);
        send(WM_DISPLAYCHANGE, 32);
        assert_eq!(wakes.get(), 2);
        send(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize);
        send(WM_TIMECHANGE, 0);
        assert_eq!(wakes.get(), 4);
        assert_eq!(
            take_owned_taskbar_display_events(),
            TaskbarDisplayEvents {
                geometry_changed: true,
                resumed: true,
                clock_changed: true,
            }
        );
        assert_eq!(
            take_owned_taskbar_display_events(),
            TaskbarDisplayEvents::default()
        );
        inventory.remove_window_hooks();
        send(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize);
        assert_eq!(wakes.get(), 5);
        drop(inventory);
        send(WM_TIMECHANGE, 0);
        assert_eq!(wakes.get(), 5);
        let _ = take_owned_taskbar_display_events();
        unsafe { DestroyWindow(hwnd).expect("destroy private fixture") };
    }
    #[test]
    fn real_snapshot_has_owned_stable_fields() {
        for window in snapshot_task_windows().unwrap() {
            assert!(!window.window_identity.is_empty());
            assert!(!window.application_identity.is_empty())
        }
    }

    #[test]
    fn native_window_events_update_inventory_between_full_reconciliations() {
        use windows::Win32::UI::Accessibility::NotifyWinEvent;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, SetWindowTextW,
            WS_POPUP,
        };

        let wake_count = Rc::new(Cell::new(0));
        let hook_wakes = Rc::clone(&wake_count);
        let mut inventory = TaskWindowInventory::subscribe_with_wake(move || {
            hook_wakes.set(hook_wakes.get() + 1);
        });
        assert!(!inventory.hooks.is_empty(), "WinEvent subscription failed");
        inventory.set_monitor_tracking(true, Instant::now());
        inventory.refresh(Instant::now()).unwrap();
        let reconcile_at = inventory.reconcile_at;
        // SAFETY: the standard STATIC class creates a test-owned HWND that
        // never takes focus, with its lifetime confined to the test thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("inventory before"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                // SAFETY: only the test-owned HWND is destroyed, on its creating thread.
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let window = TestWindow(hwnd);
        let wait_for = |inventory: &mut TaskWindowInventory, expected: Option<(&str, bool)>| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                // SAFETY: an initialized MSG receives messages only from this thread's queue.
                let mut message = MSG::default();
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
                inventory.refresh(Instant::now()).unwrap();
                let current = inventory
                    .windows
                    .get(&(hwnd.0 as isize))
                    .map(|window| (window.title.as_str(), window.cloaked));
                if current == expected {
                    assert_eq!(inventory.reconcile_at, reconcile_at);
                    let monitor = inventory.monitor_name(hwnd.0 as isize);
                    if expected.is_some() {
                        assert_eq!(monitor, task_window_monitor_name(hwnd.0 as isize).as_deref());
                        assert!(monitor.is_some());
                    } else {
                        assert!(monitor.is_none());
                    }
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "expected {expected:?}, found {current:?}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(&mut inventory, Some(("inventory before", false)));
        let child = TestWindow(
            unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    w!("inventory control"),
                    WS_CHILD,
                    0,
                    0,
                    1,
                    1,
                    Some(hwnd),
                    None,
                    None,
                    None,
                )
            }
            .unwrap(),
        );
        let before_control_activity = wake_count.get();
        for event in [
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_STATECHANGE,
            EVENT_OBJECT_NAMECHANGE,
        ] {
            unsafe {
                task_window_event(HWINEVENTHOOK::default(), event, child.0, OBJID_WINDOW.0, 0, 0, 0)
            };
        }
        assert_eq!(wake_count.get(), before_control_activity);
        // A former top-level window must still be removed after reparenting.
        let child_identity = child.0.0 as isize;
        inventory.windows.insert(child_identity, snapshot_one(child.0).unwrap());
        unsafe { NotifyWinEvent(EVENT_OBJECT_PARENTCHANGE, child.0, OBJID_WINDOW.0, 0) };
        let deadline = Instant::now() + Duration::from_secs(2);
        while inventory.windows.contains_key(&child_identity) {
            let mut message = MSG::default();
            let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
            inventory.refresh(Instant::now()).unwrap();
            assert!(Instant::now() < deadline, "parent change did not retire the task");
        }
        drop(child);

        let before_title_change = wake_count.get();
        // SAFETY: updates only the hidden, test-owned window.
        unsafe {
            SetWindowTextW(hwnd, w!("inventory after")).unwrap();
            // The hidden STATIC fixture does not announce its own title change.
            NotifyWinEvent(EVENT_OBJECT_NAMECHANGE, hwnd, OBJID_WINDOW.0, 0);
        }
        wait_for(&mut inventory, Some(("inventory after", false)));
        assert!(wake_count.get() > before_title_change);

        // Exercise the real DWM visibility transitions also used by virtual
        // desktop switches, without moving or switching any user desktop.
        const DWMWA_CLOAK: u32 = 13;
        for cloaked in [true, false] {
            let value = BOOL::from(cloaked);
            // SAFETY: changes only the test-owned HWND. DWM reads the BOOL synchronously.
            let result = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAK,
                    (&value as *const BOOL).cast(),
                    size_of::<BOOL>() as u32,
                )
            };
            assert_eq!(result, 0, "set DWM cloak state to {cloaked}");
            wait_for(&mut inventory, Some(("inventory after", cloaked)));
        }
        if inventory.fullscreen_location_hook {
            inventory.monitor_names.remove(&(hwnd.0 as isize));
            unsafe { NotifyWinEvent(EVENT_OBJECT_LOCATIONCHANGE, hwnd, OBJID_WINDOW.0, 0) };
            let deadline = Instant::now() + Duration::from_secs(2);
            while inventory.monitor_name(hwnd.0 as isize).is_none() {
                let mut message = MSG::default();
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
                inventory.refresh(Instant::now()).unwrap();
                assert!(Instant::now() < deadline, "location event did not update membership");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(inventory.reconcile_at, reconcile_at);
        }
        drop(window);
        wait_for(&mut inventory, None);
    }

    #[test]
    fn window_events_coalesce_and_force_reconciliation_on_overflow() {
        let mut events = TaskWindowEvents::default();
        events.mark_window(1);
        events.mark_window(1);
        assert_eq!(events.dirty.len(), 1);
        for identity in 2..=(TASK_WINDOW_EVENT_CAPACITY as isize + 1) {
            events.mark_window(identity);
        }
        assert!(events.rescan);
        assert!(events.dirty.is_empty());
    }
    #[test]
    fn retired_window_action_fails_closed() {
        assert!(apply_window_action(1, WindowAction::Activate).is_err())
    }
    #[test]
    fn owned_popup_topmost_promotion_is_nonactivating_and_fails_closed() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

        assert!(promote_owned_popup_topmost(0).is_err());
        assert!(promote_owned_popup_topmost(1).is_err());

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("SuperDesktop popup topmost test"),
                WS_POPUP,
                -20_000,
                -20_000,
                32,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owned popup test hwnd");
        let foreground_before = unsafe { GetForegroundWindow() };
        promote_owned_popup_topmost(hwnd.0 as isize).expect("promote owned popup");
        let foreground_after = unsafe { GetForegroundWindow() };
        assert_eq!(foreground_after, foreground_before);
        unsafe { DestroyWindow(hwnd).expect("destroy owned popup") };
        assert!(promote_owned_popup_topmost(hwnd.0 as isize).is_err());

        let production = include_str!("taskbar.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for required in [
            "pub fn promote_owned_popup_topmost",
            "owner_pid != GetCurrentProcessId()",
            "Some(HWND_TOPMOST)",
            "SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE",
        ] {
            assert!(production.contains(required), "missing {required}");
        }
    }
    #[test]
    fn retired_exact_identity_action_fails_closed() {
        assert!(
            apply_window_action_to_owned_identity(1, 99, "win:99:1", WindowAction::Restore)
                .is_err()
        )
    }

    #[test]
    fn taskbar_click_uses_live_foreground_and_minimized_state() {
        assert_eq!(
            TaskPrimaryOutcome::for_window(false, false),
            TaskPrimaryOutcome::Activated,
        );
        assert_eq!(
            TaskPrimaryOutcome::for_window(true, false),
            TaskPrimaryOutcome::Minimized,
        );
        for foreground in [false, true] {
            assert_eq!(
                TaskPrimaryOutcome::for_window(foreground, true),
                TaskPrimaryOutcome::RestoredAndActivated,
            );
        }
        assert!(activate_taskbar_window("task-group:10,20").is_err());
        assert!(activate_taskbar_window("win:99:1").is_err());
    }

    #[test]
    fn restore_path_uses_one_show_command_for_the_saved_placement() {
        let source = include_str!("taskbar.rs");
        let restore = source
            .split("fn show_with_saved_placement")
            .nth(1)
            .and_then(|tail| {
                tail.split("pub fn apply_window_action_to_owned_identity")
                    .next()
            })
            .unwrap();
        for required in ["IsIconic", "IsWindowVisible", "SW_RESTORE", "SW_SHOWNA"] {
            assert!(
                restore.contains(required),
                "missing restore token: {required}"
            );
        }
        assert_eq!(restore.matches("ShowWindowAsync(").count(), 1);
        assert!(!restore.contains("SetWindowPos"));
        assert!(!restore.contains("SetForegroundWindow"));
    }

    #[test]
    fn restoring_task_windows_keeps_their_bounds_and_maximized_state() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, IsZoomed, MSG, PM_REMOVE,
            PeekMessageW, WINDOW_STYLE, WS_MAXIMIZE, WS_POPUP,
        };

        for maximized in [false, true] {
            let state = if maximized {
                WS_MAXIMIZE
            } else {
                WINDOW_STYLE::default()
            };
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("SuperDesktop activation placement test"),
                    WS_POPUP | state,
                    -20_000,
                    -20_000,
                    320,
                    240,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("create task window");
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                let mut before = RECT::default();
                GetWindowRect(hwnd, &mut before).expect("read bounds before activation");
                assert_eq!(IsZoomed(hwnd).as_bool(), maximized);
                let wrong_owner = GetCurrentProcessId().wrapping_add(1);
                let stale = format!("win:{wrong_owner}:{:X}", hwnd.0 as usize);
                assert_eq!(
                    activate_taskbar_window(&stale),
                    Err("task-window-identity-mismatch".into()),
                );
                assert_eq!(
                    apply_switchable_window_action(&stale, WindowAction::Close),
                    Err("task-window-identity-mismatch".into()),
                );
                apply_window_action(hwnd.0 as isize, WindowAction::Restore)
                    .expect("restore visible task window");
                let mut after = RECT::default();
                GetWindowRect(hwnd, &mut after).expect("read bounds after activation");
                assert_eq!(after, before);
                assert_eq!(IsZoomed(hwnd).as_bool(), maximized);

                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                assert!(IsIconic(hwnd).as_bool());
                apply_window_action(hwnd.0 as isize, WindowAction::Restore)
                    .expect("restore minimized task window");
                let mut message = MSG::default();
                while PeekMessageW(&mut message, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                GetWindowRect(hwnd, &mut after).expect("read bounds after restore");
                let restored = !IsIconic(hwnd).as_bool();
                let still_maximized = IsZoomed(hwnd).as_bool();
                DestroyWindow(hwnd).expect("destroy task window");
                assert!(restored);
                assert_eq!(still_maximized, maximized);
                assert_eq!(after, before);
            }
        }
    }

    fn minimized_fixture(identity: &str) -> OwnedTaskWindow {
        OwnedTaskWindow {
            hwnd_identity: 42,
            process_id: 7,
            window_identity: identity.to_owned(),
            application_identity: "fixture.exe".to_owned(),
            title: "Minimized fixture".to_owned(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: true,
            foreground: false,
        }
    }

    #[test]
    fn minimized_shelf_hides_only_visible_iconic_task_candidates() {
        let source = include_str!("taskbar.rs");
        let production = source.split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("GetWindowPlacement(hwnd, &mut placement)"));
        assert!(production.contains("WPF_SETMINPOSITION"));
        assert!(production.contains("SM_XVIRTUALSCREEN"));
        assert!(production.contains("SM_YVIRTUALSCREEN"));
        assert!(!production.contains("ShowWindowAsync(hwnd, SW_HIDE)"));
    }

    #[test]
    fn minimized_shelf_eligibility_excludes_every_non_task_state() {
        assert!(minimized_shelf_eligible(&minimized_fixture("win:7:2A")));
        for mutate in [
            |window: &mut OwnedTaskWindow| window.visible = false,
            |window: &mut OwnedTaskWindow| window.minimized = false,
            |window: &mut OwnedTaskWindow| window.tool_window = true,
            |window: &mut OwnedTaskWindow| window.cloaked = true,
            |window: &mut OwnedTaskWindow| window.owned_transient = true,
        ] {
            let mut window = minimized_fixture("win:7:2A");
            mutate(&mut window);
            assert!(!minimized_shelf_eligible(&window));
        }
    }

    #[test]
    fn minimized_shelf_reconciler_is_idempotent_prunes_and_retries() {
        let window = minimized_fixture("win:7:2A");
        let mut shelf = MinimizedWindowShelf::default();
        let mut attempts = 0;
        let first = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::Shelved)
        });
        assert_eq!(attempts, 1);
        assert_eq!(first.newly_shelved, ["win:7:2A"]);
        assert!(first.failures.is_empty());
        let second = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::Shelved)
        });
        assert_eq!(attempts, 1);
        assert_eq!(second, MinimizedShelfReport::default());

        let retained = shelf.task_windows(vec![window.clone()]);
        assert_eq!(retained.len(), 1);
        assert!(retained[0].visible && retained[0].minimized);

        let mut restored = window.clone();
        restored.minimized = false;
        let _ = shelf.reconcile_with(std::slice::from_ref(&restored), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::Shelved)
        });
        let third = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::AlreadyShelved)
        });
        assert_eq!(attempts, 2);
        assert_eq!(third.newly_shelved, ["win:7:2A"]);
    }

    #[test]
    fn minimized_shelf_failure_is_reported_once_per_episode() {
        let window = minimized_fixture("win:7:2A");
        let mut shelf = MinimizedWindowShelf::default();
        let first = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            Err("fixture-placement-failed".to_owned())
        });
        assert_eq!(
            first.failures,
            [("win:7:2A".to_owned(), "fixture-placement-failed".to_owned())]
        );
        assert_eq!(
            shelf.reconcile_with(std::slice::from_ref(&window), |_| {
                Err("duplicate".to_owned())
            }),
            MinimizedShelfReport::default()
        );
        assert_eq!(
            shelf.reconcile_with(&[], |_| Err("retired".to_owned())),
            MinimizedShelfReport::default()
        );
        let retried = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            Ok(MinimizedShelfOutcome::Shelved)
        });
        assert_eq!(retried.newly_shelved, ["win:7:2A"]);
    }

    #[test]
    fn restoring_identity_cannot_be_reshelved_before_native_restore_settles() {
        let window = minimized_fixture("win:7:2A");
        let mut shelf = MinimizedWindowShelf::default();
        let _ = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            Ok(MinimizedShelfOutcome::Shelved)
        });
        shelf.begin_restore(&window.window_identity);
        let mut attempts = 0;
        let report = shelf.reconcile_with(std::slice::from_ref(&window), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::Shelved)
        });
        assert_eq!(attempts, 0);
        assert_eq!(report, MinimizedShelfReport::default());
        let mut restored = window.clone();
        restored.minimized = false;
        let _ = shelf.reconcile_with(std::slice::from_ref(&restored), |_| {
            attempts += 1;
            Ok(MinimizedShelfOutcome::Shelved)
        });
        assert_eq!(attempts, 0);
        assert!(shelf.restoring.is_empty());
    }

    #[test]
    fn minimized_shelf_native_adapter_rejects_retired_identity_and_has_no_geometry_fallback() {
        assert_eq!(
            shelve_minimized_window_to_owned_identity(1, 99, "win:99:1"),
            Ok(MinimizedShelfOutcome::NoLongerEligible)
        );
        let source = include_str!("taskbar.rs");
        let adapter = source
            .split("pub fn shelve_minimized_window_to_owned_identity")
            .nth(1)
            .and_then(|tail| tail.split("impl MinimizedWindowShelf").next())
            .expect("minimized shelf adapter source");
        for required in [
            "GetWindowPlacement",
            "SetWindowPlacement",
            "WPF_SETMINPOSITION",
            "SM_XVIRTUALSCREEN",
            "SM_YVIRTUALSCREEN",
            "minimized_shelf_eligible",
            "observed.process_id != process_id",
            "observed.window_identity != window_identity",
        ] {
            assert!(
                adapter.contains(required),
                "missing shelf token: {required}"
            );
        }
        for forbidden in [
            "SetWindowLongPtrW",
            "SetWindowPos",
            "SW_HIDE",
            "WS_EX_TOOLWINDOW",
        ] {
            assert!(
                !adapter.contains(forbidden),
                "forbidden shelf fallback: {forbidden}"
            );
        }
        assert!(source.contains("MinimizedShelfEpisode::Shelved(window.clone())"));
        assert!(source.contains("pub fn task_windows"));
    }
    #[test]
    fn taskbar_resize_style_rejects_invalid_and_foreign_windows() {
        assert!(set_owned_taskbar_resizable(0, true).is_err());
        assert!(set_owned_taskbar_resizable(1, true).is_err());
        assert!(set_owned_taskbar_resizable(1, false).is_err());
        let foreground = unsafe { GetForegroundWindow() };
        if !foreground.0.is_null() {
            let mut process_id = 0;
            unsafe { GetWindowThreadProcessId(foreground, Some(&mut process_id)) };
            if process_id != 0 && process_id != unsafe { GetCurrentProcessId() } {
                assert!(set_owned_taskbar_resizable(foreground.0 as isize, true).is_err());
            }
        }
        let production = include_str!("taskbar.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for required in [
            "owner_pid != GetCurrentProcessId()",
            "WS_THICKFRAME",
            "SWP_FRAMECHANGED",
            "GetWindowLongPtrW(hwnd, GWL_STYLE)",
            "SetWindowSubclass",
            "message == WM_NCHITTEST && ref_data & TASKBAR_LOCKED != 0",
            "RemoveWindowSubclass",
            "WM_ENTERSIZEMOVE",
            "WM_EXITSIZEMOVE | WM_NCDESTROY",
            "catch_unwind(AssertUnwindSafe",
        ] {
            assert!(production.contains(required));
        }
        assert!(!production.contains("Shell_TrayWnd"));
    }

    #[test]
    fn taskbar_resize_quantizes_to_exact_physical_row_heights() {
        assert_eq!(quantized_taskbar_outer_height(1, 96), (1, 40));
        assert_eq!(quantized_taskbar_outer_height(59, 96), (1, 40));
        assert_eq!(quantized_taskbar_outer_height(60, 96), (2, 80));
        assert_eq!(quantized_taskbar_outer_height(100, 96), (3, 120));
        assert_eq!(quantized_taskbar_outer_height(90, 144), (2, 120));
        assert_eq!(quantized_taskbar_outer_height(10_000, 192), (3, 240));
        let production = include_str!("taskbar.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        for required in ["WM_SIZING", "WMSZ_TOP", "GetDpiForWindow", "proposed.top ="] {
            assert!(
                production.contains(required),
                "missing resize quantization: {required}"
            );
        }
    }
    #[test]
    fn taskbar_auto_hide_adapters_reject_invalid_and_foreign_windows() {
        assert!(move_owned_taskbar_client(0, 0, 0, 100, 40).is_err());
        assert!(move_owned_taskbar_client(1, 0, 0, 100, 40).is_err());
        assert!(move_owned_taskbar_client(0, 0, 0, 0, 40).is_err());
        let foreground = unsafe { GetForegroundWindow() };
        if !foreground.0.is_null() {
            let mut process_id = 0;
            unsafe { GetWindowThreadProcessId(foreground, Some(&mut process_id)) };
            if process_id != 0 && process_id != unsafe { GetCurrentProcessId() } {
                assert!(move_owned_taskbar_client(foreground.0 as isize, 0, 0, 100, 40).is_err());
            }
        }
        let production = include_str!("taskbar.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        for token in [
            "GetCursorPos",
            "owner_pid != GetCurrentProcessId()",
            "taskbar-endpoint-foreign",
            "configure_and_show_taskbar_window(hwnd_identity, left, top, width, height)",
            "taskbar-reveal-message-register",
            "if message == 0",
            "PostMessageW",
        ] {
            assert!(production.contains(token));
        }
        assert!(!production.contains("Shell_TrayWnd"));
    }
    #[test]
    fn owned_taskbar_endpoint_move_is_exact_idempotent_and_rejects_retirement() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        use windows::core::w;

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("SuperDesktop owned auto-hide test"),
                WS_POPUP,
                -20_000,
                -20_000,
                32,
                32,
                None,
                None,
                None,
                None,
            )
        }
        .expect("owned test hwnd");
        assert!(move_owned_taskbar_client(hwnd.0 as isize, -1800, 900, 640, 70).unwrap());
        assert!(!move_owned_taskbar_client(hwnd.0 as isize, -1800, 900, 640, 70).unwrap());
        let mut client = RECT::default();
        let mut origin = POINT::default();
        unsafe {
            GetClientRect(hwnd, &mut client).unwrap();
            assert!(ClientToScreen(hwnd, &mut origin).as_bool());
        }
        assert_eq!((origin.x, origin.y), (-1800, 900));
        assert_eq!(
            (client.right - client.left, client.bottom - client.top),
            (640, 70)
        );
        assert!(set_owned_taskbar_auto_hide_clip(hwnd.0 as isize, true).unwrap());
        let mut region = RECT::default();
        let region_type =
            unsafe { windows::Win32::Graphics::Gdi::GetWindowRgnBox(hwnd, &mut region) };
        assert_ne!(region_type.0, 0);
        assert_eq!((region.top, region.bottom), (68, 70));
        assert!(set_owned_taskbar_edge_clip(hwnd.0 as isize, true, TaskbarEdge::Top).unwrap());
        let region_type =
            unsafe { windows::Win32::Graphics::Gdi::GetWindowRgnBox(hwnd, &mut region) };
        assert_ne!(region_type.0, 0);
        assert_eq!((region.top, region.bottom), (0, 2));
        assert!(set_owned_taskbar_auto_hide_clip(hwnd.0 as isize, false).unwrap());

        assert!(set_owned_taskbar_dock(hwnd.0 as isize, true, TaskbarEdge::Top).unwrap());
        let (client_x, client_y, client_width, client_height) =
            owned_window_client_rect(hwnd.0 as isize).unwrap();
        let mut outer = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut outer).unwrap() };
        let frame_left = client_x - outer.left;
        let frame_top = client_y - outer.top;
        assert!(frame_left > 0 && frame_top > 0);
        for (edge, strip_top) in [
            (TaskbarEdge::Top, frame_top),
            (TaskbarEdge::Bottom, frame_top + client_height - 2),
        ] {
            assert!(set_owned_taskbar_edge_clip(hwnd.0 as isize, true, edge).unwrap());
            let region_type =
                unsafe { windows::Win32::Graphics::Gdi::GetWindowRgnBox(hwnd, &mut region) };
            assert_ne!(region_type.0, 0);
            assert_eq!(
                (region.left, region.top, region.right, region.bottom),
                (frame_left, strip_top, frame_left + client_width, strip_top + 2),
            );
        }
        assert!(set_owned_taskbar_auto_hide_clip(hwnd.0 as isize, false).unwrap());
        unsafe { DestroyWindow(hwnd).unwrap() };
        assert!(move_owned_taskbar_client(hwnd.0 as isize, 0, 0, 640, 70).is_err());
        assert!(set_owned_taskbar_auto_hide_clip(hwnd.0 as isize, true).is_err());
    }
    #[test]
    fn task_manager_path_is_canonical_system32_regular_file() {
        let path = task_manager_path().unwrap();
        assert!(path.is_absolute());
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("Taskmgr.exe")
        );
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(metadata.is_file());
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    }

    #[test]
    fn system_control_context_launches_have_only_compile_time_settings_targets() {
        let production = include_str!("taskbar.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default();
        assert_eq!(production.matches("ms-settings:apps-volume").count(), 1);
        assert_eq!(production.matches("ms-settings:sound").count(), 1);
        for forbidden in ["explorer.exe", "powershell.exe", "cmd.exe"] {
            assert!(
                !production.contains(forbidden),
                "delegated context launch: {forbidden}"
            );
        }
    }

    #[test]
    fn windows_are_arranged_side_by_side_and_stacked_inside_the_area() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        let area = (200, 200, 1000, 800);
        // SAFETY: the two test windows belong to this thread and are destroyed below.
        let windows = [0, 1].map(|_| unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("arrange"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                300,
                300,
                320,
                240,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        });
        let ids = windows.map(|window| window.0 as isize);
        let rects = || {
            windows.map(|window| {
                let mut rect = RECT::default();
                unsafe { GetWindowRect(window, &mut rect) }.unwrap();
                rect
            })
        };
        assert!(arrange_windows(WindowArrangement::SideBySide, &ids, area));
        let [first, second] = rects();
        assert!(first.right <= second.left + 20 || second.right <= first.left + 20);
        assert!(arrange_windows(WindowArrangement::Stacked, &ids, area));
        let [first, second] = rects();
        assert!(first.bottom <= second.top + 20 || second.bottom <= first.top + 20);
        // A process without DPI awareness sees scaled coordinates.
        assert!(first.right.max(second.right) - first.left.min(second.left) <= area.2 - area.0 + 40);
        assert!(first.bottom.max(second.bottom) - first.top.min(second.top) <= area.3 - area.1 + 40);
        assert!(arrange_windows(WindowArrangement::Cascade, &ids, area));
        assert!(!arrange_windows(WindowArrangement::Cascade, &[], area));
        for window in windows {
            unsafe { DestroyWindow(window) }.unwrap();
        }
    }
    /// Takes the keyboard away from whatever is in front, so it only runs on request.
    #[test]
    #[ignore = "moves the foreground window on the real desktop"]
    fn a_background_program_can_still_bring_a_window_to_the_front() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetForegroundWindow, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;
        let before = unsafe { GetForegroundWindow() };
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("SuperDesktop foreground fixture"),
                WS_POPUP | WS_VISIBLE,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )
        }
        .expect("create a visible test window");
        assert_ne!(before, hwnd);
        let result = apply_window_action(hwnd.0 as isize, WindowAction::Activate);
        let front = unsafe { GetForegroundWindow() };
        let _ = super::bring_to_foreground(before);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(front, hwnd);
        result.expect("the window came to the front");
    }

}
