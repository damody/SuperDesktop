//! Shell-owned Windows-key routing with bounded thread and hook lifetime.

use std::{
    cell::OnceCell,
    mem::size_of,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::{
        DataExchange::{
            CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
            IsClipboardFormatAvailable, OpenClipboard,
        },
        Threading::GetCurrentThreadId,
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_LSHIFT, VK_LWIN, VK_MENU,
            VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
        },
        Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::{
            CallNextHookEx, FindWindowW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE,
            PeekMessageW, PostThreadMessageW, SW_SHOWNORMAL, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
            WM_SYSKEYUP,
        },
    },
};
use windows::core::w;

const VK_A: u32 = 0x41;
const VK_D: u32 = 0x44;
const VK_E: u32 = 0x45;
const VK_N: u32 = 0x4e;
const VK_S: u32 = 0x53;
const VK_SPACE: u32 = 0x20;
const VK_TAB: u32 = 0x09;
const CF_BITMAP_FORMAT: u32 = 2;
const CF_DIB_FORMAT: u32 = 8;
const CF_DIBV5_FORMAT: u32 = 17;
const SCREEN_SNIP_CLIPBOARD_DEADLINE: Duration = Duration::from_secs(10);
const SCREEN_SNIP_CANCEL_GRACE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenSnipCompletion {
    Captured,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ClipboardObservation {
    sequence: u32,
    image_advertised: bool,
    image_materialized: bool,
}

fn clipboard_observation() -> ClipboardObservation {
    // SAFETY: both APIs are observation-only and do not open or retain the clipboard.
    unsafe {
        let formats = [CF_BITMAP_FORMAT, CF_DIB_FORMAT, CF_DIBV5_FORMAT]
            .map(|format| IsClipboardFormatAvailable(format).is_ok());
        let image_advertised = any_image_format_available(formats);
        let image_materialized = image_advertised && clipboard_image_handle_available(formats);
        ClipboardObservation {
            sequence: GetClipboardSequenceNumber(),
            image_advertised,
            image_materialized,
        }
    }
}

fn any_image_format_available(formats: [bool; 3]) -> bool {
    formats.into_iter().any(|available| available)
}

unsafe fn clipboard_image_handle_available(formats: [bool; 3]) -> bool {
    // SAFETY: the clipboard is opened only for non-owning handle observation and is
    // closed before return. The returned handles are neither locked nor read.
    if unsafe { OpenClipboard(None) }.is_err() {
        return false;
    }
    let available = formats
        .into_iter()
        .zip([CF_BITMAP_FORMAT, CF_DIB_FORMAT, CF_DIBV5_FORMAT])
        .any(|(advertised, format)| advertised && unsafe { GetClipboardData(format) }.is_ok());
    let _ = unsafe { CloseClipboard() };
    available
}

fn clipboard_image_completed(
    baseline: ClipboardObservation,
    current: ClipboardObservation,
) -> bool {
    current.sequence != baseline.sequence && current.image_advertised && current.image_materialized
}

fn async_key_observed(key: i32) -> bool {
    // SAFETY: key is a fixed virtual-key code and the call has no retained state.
    let state = unsafe { GetAsyncKeyState(key) } as u16;
    state & 0x8001 != 0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScreenSnipTerminalDecision {
    Wait,
    Captured,
    Cancelled,
    TimedOut,
}

fn screen_snip_terminal_decision(
    baseline: ClipboardObservation,
    current: ClipboardObservation,
    capture_intent: bool,
    escape_observed: bool,
    deadline_elapsed: bool,
) -> ScreenSnipTerminalDecision {
    if clipboard_image_completed(baseline, current) {
        ScreenSnipTerminalDecision::Captured
    } else if !deadline_elapsed {
        ScreenSnipTerminalDecision::Wait
    } else if escape_observed && !capture_intent {
        ScreenSnipTerminalDecision::Cancelled
    } else {
        ScreenSnipTerminalDecision::TimedOut
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ShellHotkeyAction {
    OpenExplorer = 1 << 0,
    ShowDesktop = 1 << 1,
    CycleInput = 1 << 2,
    OpenSearch = 1 << 3,
    OpenTaskView = 1 << 4,
    OpenNetworkPower = 1 << 5,
    OpenNotifications = 1 << 6,
    CycleInputPrevious = 1 << 7,
    AltTabForward = 1 << 8,
    AltTabBackward = 1 << 9,
    AltTabCommit = 1 << 10,
    AltTabCancel = 1 << 11,
    OpenScreenSnip = 1 << 12,
    ToggleStart = 1 << 13,
    ActivateTaskbarItem = 1 << 14,
}

impl ShellHotkeyAction {
    fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::OpenExplorer),
            2 => Some(Self::ShowDesktop),
            4 => Some(Self::CycleInput),
            8 => Some(Self::OpenSearch),
            16 => Some(Self::OpenTaskView),
            32 => Some(Self::OpenNetworkPower),
            64 => Some(Self::OpenNotifications),
            128 => Some(Self::CycleInputPrevious),
            256 => Some(Self::AltTabForward),
            512 => Some(Self::AltTabBackward),
            1024 => Some(Self::AltTabCommit),
            2048 => Some(Self::AltTabCancel),
            4096 => Some(Self::OpenScreenSnip),
            8192 => Some(Self::ToggleStart),
            16384 => Some(Self::ActivateTaskbarItem),
            _ => None,
        }
    }
}

static ACTIVE_KEY: AtomicU32 = AtomicU32::new(0);
static LAUNCHER_SHORTCUT_ENABLED: AtomicBool = AtomicBool::new(false);
static WINDOWS_KEY_GESTURE: AtomicU32 = AtomicU32::new(0);
static TRACKED_MODIFIERS: AtomicU32 = AtomicU32::new(0);
static REQUESTED: AtomicU32 = AtomicU32::new(0);
static ALT_TAB_ACTIVE: AtomicBool = AtomicBool::new(false);
static ALT_TAB_DELTA: AtomicI32 = AtomicI32::new(0);
/// Zero-based taskbar position of the latest Windows+number request.
static TASKBAR_ITEM: AtomicU32 = AtomicU32::new(0);
/// Explorer handles its own shortcuts. Only taskbar replacements are routed here.
static BESIDE_EXPLORER: AtomicBool = AtomicBool::new(false);

thread_local! {
    // Windows invokes the low-level callback on the thread that installed the hook.
    static WAKE_TASKBAR: OnceCell<Box<dyn Fn()>> = const { OnceCell::new() };
}

const TRACKED_LWIN: u32 = 1 << 0;
const TRACKED_RWIN: u32 = 1 << 1;
const TRACKED_LSHIFT: u32 = 1 << 2;
const TRACKED_RSHIFT: u32 = 1 << 3;

fn modifier_bit(vk_code: u32) -> u32 {
    match vk_code {
        code if code == u32::from(VK_LWIN.0) => TRACKED_LWIN,
        code if code == u32::from(VK_RWIN.0) => TRACKED_RWIN,
        code if code == u32::from(VK_LSHIFT.0) => TRACKED_LSHIFT,
        code if code == u32::from(VK_RSHIFT.0) => TRACKED_RSHIFT,
        _ => 0,
    }
}

fn update_tracked_modifiers(state: u32, vk_code: u32, key_down: bool, key_up: bool) -> u32 {
    let bit = modifier_bit(vk_code);
    if bit == 0 {
        state
    } else if key_down {
        state | bit
    } else if key_up {
        state & !bit
    } else {
        state
    }
}

fn request(action: ShellHotkeyAction) {
    match action {
        ShellHotkeyAction::AltTabForward => {
            ALT_TAB_DELTA.fetch_add(1, Ordering::AcqRel);
        }
        ShellHotkeyAction::AltTabBackward => {
            ALT_TAB_DELTA.fetch_sub(1, Ordering::AcqRel);
        }
        _ => {
            REQUESTED.fetch_or(action as u32, Ordering::AcqRel);
        }
    }
    WAKE_TASKBAR.with(|wake| {
        if let Some(wake) = wake.get() {
            wake();
        }
    });
}

fn action_for_key(
    vk_code: u32,
    control: bool,
    alt: bool,
    shift: bool,
) -> Option<ShellHotkeyAction> {
    if control || alt {
        return None;
    }
    match vk_code {
        VK_E if !shift => Some(ShellHotkeyAction::OpenExplorer),
        VK_D if !shift => Some(ShellHotkeyAction::ShowDesktop),
        VK_SPACE if shift => Some(ShellHotkeyAction::CycleInputPrevious),
        VK_SPACE => Some(ShellHotkeyAction::CycleInput),
        VK_S if shift => Some(ShellHotkeyAction::OpenScreenSnip),
        VK_S => Some(ShellHotkeyAction::OpenSearch),
        VK_TAB if !shift => Some(ShellHotkeyAction::OpenTaskView),
        VK_A if !shift => Some(ShellHotkeyAction::OpenNetworkPower),
        VK_N if !shift => Some(ShellHotkeyAction::OpenNotifications),
        _ if !shift && taskbar_item_for_key(vk_code).is_some() => {
            Some(ShellHotkeyAction::ActivateTaskbarItem)
        }
        _ => None,
    }
}

/// Shortcuts whose Windows surface belongs to the replaced taskbar. Everything
/// else, including Task View, Alt+Tab and snapping, stays with Windows.
fn beside_explorer_action(
    vk_code: u32,
    control: bool,
    alt: bool,
    shift: bool,
) -> Option<ShellHotkeyAction> {
    action_for_key(vk_code, control, alt, shift).filter(|action| {
        matches!(
            action,
            ShellHotkeyAction::OpenSearch
                | ShellHotkeyAction::OpenNetworkPower
                | ShellHotkeyAction::OpenNotifications
                | ShellHotkeyAction::ActivateTaskbarItem
        )
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BesideExplorerState {
    /// Windows key of the current gesture, or zero.
    windows_key: u32,
    /// The key was pressed alone so far.
    standalone: bool,
    /// Explorer did not see the other key of a routed shortcut.
    hidden_chord: bool,
    /// Routed key whose release must also be consumed.
    active_key: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BesideExplorerResult {
    Pass,
    Consume,
    /// Release the Windows key after an unassigned key, so that Explorer does
    /// not open its own Start menu.
    MaskedRelease,
}

#[derive(Clone, Copy, Debug, Default)]
struct KeyModifiers {
    windows: bool,
    control: bool,
    alt: bool,
    shift: bool,
}

/// The Windows key itself always reaches Windows, so unrouted shortcuts such as
/// Windows+R, Windows+L and Windows+arrow keep working.
fn reduce_beside_explorer(
    vk_code: u32,
    key_down: bool,
    held: KeyModifiers,
    launcher_shortcut_enabled: bool,
    state: BesideExplorerState,
) -> (
    BesideExplorerResult,
    Option<ShellHotkeyAction>,
    BesideExplorerState,
) {
    use BesideExplorerResult::{Consume, MaskedRelease, Pass};
    let mut next = state;
    if is_windows_key(vk_code) {
        if key_down {
            // The release can be missed on the secure desktop. A key that was not
            // held before this event always starts a new gesture.
            if !held.windows || state.windows_key == 0 {
                next = BesideExplorerState {
                    windows_key: vk_code,
                    standalone: !(held.control || held.alt || held.shift),
                    ..Default::default()
                };
            } else if state.windows_key != vk_code {
                next.standalone = false;
            }
            return (Pass, None, next);
        }
        if state.windows_key != vk_code {
            return (Pass, None, state);
        }
        next = BesideExplorerState {
            active_key: state.active_key,
            ..Default::default()
        };
        return if state.standalone {
            (MaskedRelease, Some(ShellHotkeyAction::ToggleStart), next)
        } else if state.hidden_chord {
            (MaskedRelease, None, next)
        } else {
            (Pass, None, next)
        };
    }
    if state.active_key == vk_code {
        if !key_down {
            next.active_key = 0;
        }
        return (Consume, None, next);
    }
    if !key_down {
        return (Pass, None, state);
    }
    next.standalone = false;
    let action = if held.windows {
        beside_explorer_action(vk_code, held.control, held.alt, held.shift)
    } else if vk_code == u32::from(VK_ESCAPE.0) && held.control && !held.alt && !held.shift {
        Some(ShellHotkeyAction::ToggleStart)
    } else if launcher_shortcut_enabled
        && vk_code == VK_SPACE
        && held.control
        && held.alt
        && !held.shift
    {
        Some(ShellHotkeyAction::OpenSearch)
    } else {
        None
    };
    if action.is_some() {
        next.active_key = vk_code;
        next.hidden_chord |= held.windows;
        return (Consume, action, next);
    }
    (Pass, None, next)
}

const UNASSIGNED_KEY: u16 = 0xe8;
const OWN_INPUT_TAG: usize = 0x5344_4b31;

fn send_masked_release(vk_code: u32) -> bool {
    let key = |vk: u16, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OWN_INPUT_TAG,
            },
        },
    };
    let inputs = [
        key(UNASSIGNED_KEY, Default::default()),
        key(UNASSIGNED_KEY, KEYEVENTF_KEYUP),
        key(vk_code as u16, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
    ];
    // SAFETY: the array holds initialized keyboard input of the declared size.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

thread_local! {
    static BESIDE_EXPLORER_STATE: std::cell::Cell<BesideExplorerState> =
        const { std::cell::Cell::new(BesideExplorerState {
            windows_key: 0,
            standalone: false,
            hidden_chord: false,
            active_key: 0,
        }) };
}

/// Returns whether the hook must consume this event.
fn handle_beside_explorer(event: &KBDLLHOOKSTRUCT, key_down: bool) -> bool {
    if event.dwExtraInfo == OWN_INPUT_TAG {
        return false;
    }
    // SAFETY: read-only key state queries. The state does not include this event yet.
    let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
    let held = KeyModifiers {
        windows: down(VK_LWIN.0) || down(VK_RWIN.0),
        control: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        shift: down(VK_SHIFT.0),
    };
    let (result, action, next) = reduce_beside_explorer(
        event.vkCode,
        key_down,
        held,
        LAUNCHER_SHORTCUT_ENABLED.load(Ordering::Acquire) && !down(VK_RMENU.0),
        BESIDE_EXPLORER_STATE.get(),
    );
    BESIDE_EXPLORER_STATE.set(next);
    if let Some(action) = action {
        store_taskbar_item(action, event.vkCode);
        request(action);
    }
    match result {
        BesideExplorerResult::Pass => false,
        BesideExplorerResult::Consume => true,
        BesideExplorerResult::MaskedRelease => send_masked_release(event.vkCode),
    }
}

fn store_taskbar_item(action: ShellHotkeyAction, vk_code: u32) {
    if action == ShellHotkeyAction::ActivateTaskbarItem
        && let Some(item) = taskbar_item_for_key(vk_code)
    {
        TASKBAR_ITEM.store(item, Ordering::Release);
    }
}

/// Windows+1 selects the first taskbar item and Windows+0 the tenth.
fn taskbar_item_for_key(vk_code: u32) -> Option<u32> {
    match vk_code {
        0x31..=0x39 => Some(vk_code - 0x31),
        0x30 => Some(9),
        _ => None,
    }
}

/// Opens the Windows-registered built-in image-snipping overlay and waits for
/// Snipping Tool to publish a selected image before releasing its protocol broker.
pub fn open_screen_snipping_overlay() -> Result<ScreenSnipCompletion, String> {
    let explorer_preexisting = super::explorer_recovery::trusted_explorer_shell_present()
        .map_err(|error| format!("screen-snipping Explorer observation failed: {error}"))?;
    if !explorer_preexisting {
        super::explorer_recovery::recover_explorer_shell()
            .map_err(|error| format!("screen-snipping Explorer broker launch failed: {error}"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if temporary_explorer_broker_ready() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !temporary_explorer_broker_ready() {
            let _ = super::explorer_recovery::shutdown_trusted_explorer_shell();
            return Err("screen-snipping Explorer broker did not become ready".to_owned());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let cleanup_broker = || {
        if !explorer_preexisting {
            super::explorer_recovery::shutdown_trusted_explorer_shell()
                .map(|_| ())
                .map_err(|error| format!("screen-snipping Explorer broker cleanup failed: {error}"))
        } else {
            Ok(())
        }
    };
    let finish = |result: Result<ScreenSnipCompletion, String>| {
        let cleanup = cleanup_broker();
        match (result, cleanup) {
            (Ok(completion), Ok(())) => Ok(completion),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(cleanup)) => Err(cleanup),
            (Err(error), Err(cleanup)) => Err(format!("{error}; {cleanup}")),
        }
    };
    let clipboard_before = clipboard_observation();
    let mut execute = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpFile: w!("ms-screenclip:///?source=HotKey"),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the URI is compile-time fixed and remains live for the
    // synchronous Shell admission; no process handle is requested or retained.
    let result = unsafe { ShellExecuteExW(&mut execute) }
        .map_err(|error| format!("screen-snipping Shell activation failed: {error}"));
    if let Err(error) = result {
        return finish(Err(error));
    }
    let appear_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < appear_deadline && !screen_snipping_overlay_visible() {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !screen_snipping_overlay_visible() {
        return finish(Err("screen-snipping overlay did not appear".to_owned()));
    }
    let mut capture_intent = false;
    let mut escape_observed = false;
    let dismiss_deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < dismiss_deadline && screen_snipping_overlay_visible() {
        capture_intent |= async_key_observed(i32::from(VK_LBUTTON.0));
        escape_observed |= async_key_observed(i32::from(VK_ESCAPE.0));
        std::thread::sleep(Duration::from_millis(25));
    }
    if screen_snipping_overlay_visible() {
        return finish(Err("screen-snipping overlay dismissal timed out".to_owned()));
    }
    let completion_deadline = Instant::now()
        + if escape_observed && !capture_intent {
            SCREEN_SNIP_CANCEL_GRACE
        } else {
            SCREEN_SNIP_CLIPBOARD_DEADLINE
        };
    while Instant::now() < completion_deadline {
        if screen_snip_terminal_decision(
            clipboard_before,
            clipboard_observation(),
            capture_intent,
            escape_observed,
            false,
        ) == ScreenSnipTerminalDecision::Captured
        {
            return finish(Ok(ScreenSnipCompletion::Captured));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    match screen_snip_terminal_decision(
        clipboard_before,
        clipboard_observation(),
        capture_intent,
        escape_observed,
        true,
    ) {
        ScreenSnipTerminalDecision::Captured => finish(Ok(ScreenSnipCompletion::Captured)),
        ScreenSnipTerminalDecision::Cancelled => finish(Ok(ScreenSnipCompletion::Cancelled)),
        ScreenSnipTerminalDecision::Wait | ScreenSnipTerminalDecision::TimedOut => finish(Err(
            "screen-snipping clipboard image publication timed out".to_owned(),
        )),
    }
}

fn screen_snipping_overlay_visible() -> bool {
    unsafe { FindWindowW(w!("SnipOverlayRootWindow"), None) }.is_ok()
}

fn temporary_explorer_broker_ready() -> bool {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }.is_ok()
        && super::explorer_recovery::trusted_explorer_shell_present().unwrap_or(false)
}

fn reduce_shell_hotkey(
    vk_code: u32,
    key_down: bool,
    key_up: bool,
    windows_down: bool,
    control: bool,
    alt: bool,
    shift: bool,
    active_key: u32,
    launcher_shortcut_enabled: bool,
) -> (bool, Option<ShellHotkeyAction>, u32) {
    if active_key == vk_code && active_key != 0 {
        if key_up {
            return (true, None, 0);
        }
        if key_down {
            return (true, None, active_key);
        }
    }
    if key_down {
        let action = if windows_down {
            action_for_key(vk_code, control, alt, shift)
        } else if launcher_shortcut_enabled && vk_code == VK_SPACE && control && alt && !shift {
            Some(ShellHotkeyAction::OpenSearch)
        } else {
            None
        };
        if let Some(action) = action {
            return (true, Some(action), vk_code);
        }
    }
    (false, None, active_key)
}

const WINDOWS_GESTURE_IDLE: u32 = 0;
const WINDOWS_GESTURE_CANDIDATE_LWIN: u32 = 1;
const WINDOWS_GESTURE_CANDIDATE_RWIN: u32 = 2;
const WINDOWS_GESTURE_CANCELLED_LWIN: u32 = 3;
const WINDOWS_GESTURE_CANCELLED_RWIN: u32 = 4;

fn is_windows_key(vk_code: u32) -> bool {
    vk_code == u32::from(VK_LWIN.0) || vk_code == u32::from(VK_RWIN.0)
}

fn candidate_windows_gesture(vk_code: u32) -> u32 {
    if vk_code == u32::from(VK_LWIN.0) {
        WINDOWS_GESTURE_CANDIDATE_LWIN
    } else {
        WINDOWS_GESTURE_CANDIDATE_RWIN
    }
}

fn tracked_windows_key(state: u32) -> Option<u32> {
    match state {
        WINDOWS_GESTURE_CANDIDATE_LWIN | WINDOWS_GESTURE_CANCELLED_LWIN => {
            Some(u32::from(VK_LWIN.0))
        }
        WINDOWS_GESTURE_CANDIDATE_RWIN | WINDOWS_GESTURE_CANCELLED_RWIN => {
            Some(u32::from(VK_RWIN.0))
        }
        _ => None,
    }
}

fn cancel_windows_gesture(state: u32) -> u32 {
    match state {
        WINDOWS_GESTURE_CANDIDATE_LWIN => WINDOWS_GESTURE_CANCELLED_LWIN,
        WINDOWS_GESTURE_CANDIDATE_RWIN => WINDOWS_GESTURE_CANCELLED_RWIN,
        _ => state,
    }
}

fn reduce_standalone_windows_key(
    vk_code: u32,
    key_down: bool,
    key_up: bool,
    modifier_down: bool,
    state: u32,
) -> (bool, Option<ShellHotkeyAction>, u32) {
    if key_down && is_windows_key(vk_code) {
        if state == WINDOWS_GESTURE_IDLE {
            let candidate = candidate_windows_gesture(vk_code);
            return (
                true,
                None,
                if modifier_down {
                    cancel_windows_gesture(candidate)
                } else {
                    candidate
                },
            );
        }
        let next_state = if tracked_windows_key(state) == Some(vk_code) {
            state
        } else {
            cancel_windows_gesture(state)
        };
        return (true, None, next_state);
    }
    if key_down {
        return (false, None, cancel_windows_gesture(state));
    }
    if key_up && is_windows_key(vk_code) {
        let matching = tracked_windows_key(state) == Some(vk_code);
        let action = (matching
            && matches!(
                state,
                WINDOWS_GESTURE_CANDIDATE_LWIN | WINDOWS_GESTURE_CANDIDATE_RWIN
            ))
        .then_some(ShellHotkeyAction::ToggleStart);
        return (
            true,
            action,
            if matching {
                WINDOWS_GESTURE_IDLE
            } else {
                state
            },
        );
    }
    (false, None, state)
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    catch_unwind(AssertUnwindSafe(|| {
        if code != HC_ACTION as i32 || lparam.0 == 0 {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        // SAFETY: HC_ACTION guarantees lparam points to a KBDLLHOOKSTRUCT for this callback.
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        let key_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
        let key_up = message == WM_KEYUP || message == WM_SYSKEYUP;
        if BESIDE_EXPLORER.load(Ordering::Acquire) {
            if (key_down || key_up) && handle_beside_explorer(event, key_down) {
                return LRESULT(1);
            }
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        let tracked = update_tracked_modifiers(
            TRACKED_MODIFIERS.load(Ordering::Acquire),
            event.vkCode,
            key_down,
            key_up,
        );
        TRACKED_MODIFIERS.store(tracked, Ordering::Release);
        let windows_down = tracked & (TRACKED_LWIN | TRACKED_RWIN) != 0
            || unsafe { GetAsyncKeyState(i32::from(VK_LWIN.0)) } < 0
            || unsafe { GetAsyncKeyState(i32::from(VK_RWIN.0)) } < 0;
        let control = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) } < 0;
        let alt = unsafe { GetAsyncKeyState(i32::from(VK_MENU.0)) } < 0;
        let shift = tracked & (TRACKED_LSHIFT | TRACKED_RSHIFT) != 0
            || unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) } < 0;
        let active_key = ACTIVE_KEY.load(Ordering::Acquire);
        let windows_key_gesture = WINDOWS_KEY_GESTURE.load(Ordering::Acquire);
        let alt_tab_active = ALT_TAB_ACTIVE.load(Ordering::Acquire);
        if (alt_tab_active || (key_down && alt && !windows_down && !control))
            && event.vkCode == VK_TAB
        {
            ALT_TAB_ACTIVE.store(true, Ordering::Release);
            if key_down {
                request(if shift {
                    ShellHotkeyAction::AltTabBackward
                } else {
                    ShellHotkeyAction::AltTabForward
                });
            }
            return LRESULT(1);
        }
        if alt_tab_active && key_down && event.vkCode == 0x1b {
            ALT_TAB_ACTIVE.store(false, Ordering::Release);
            request(ShellHotkeyAction::AltTabCancel);
            return LRESULT(1);
        }
        if alt_tab_active && key_up && matches!(event.vkCode, 0x12 | 0xa4 | 0xa5) {
            ALT_TAB_ACTIVE.store(false, Ordering::Release);
            request(ShellHotkeyAction::AltTabCommit);
        }
        let (windows_consume, windows_request, next_windows_key_gesture) =
            reduce_standalone_windows_key(
                event.vkCode,
                key_down,
                key_up,
                control || alt || shift,
                windows_key_gesture,
            );
        WINDOWS_KEY_GESTURE.store(next_windows_key_gesture, Ordering::Release);
        let (chord_consume, chord_request, next_key) = reduce_shell_hotkey(
            event.vkCode,
            key_down,
            key_up,
            windows_down,
            control,
            alt,
            shift,
            active_key,
            LAUNCHER_SHORTCUT_ENABLED.load(Ordering::Acquire)
                && event.vkCode == VK_SPACE
                // AltGr can appear as Ctrl+Right Alt on some keyboard layouts.
                && unsafe { GetAsyncKeyState(i32::from(VK_RMENU.0)) } >= 0,
        );
        ACTIVE_KEY.store(next_key, Ordering::Release);
        if let Some(request) = windows_request.or(chord_request) {
            store_taskbar_item(request, event.vkCode);
            self::request(request);
        }
        if windows_consume || chord_consume {
            return LRESULT(1);
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }))
    .unwrap_or(LRESULT(0))
}

pub struct ShellHotkeys {
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl ShellHotkeys {
    pub fn start() -> Result<Self, String> {
        Self::start_with_wake(|| {})
    }

    /// Handles only the shortcuts of the taskbar that this product replaced.
    pub fn start_beside_explorer(wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::start_hook(wake, true)
    }

    /// `wake` runs in the native hook. It must return promptly without blocking.
    pub fn start_with_wake(wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::start_hook(wake, false)
    }

    fn start_hook(
        wake: impl Fn() + Send + 'static,
        beside_explorer: bool,
    ) -> Result<Self, String> {
        BESIDE_EXPLORER.store(beside_explorer, Ordering::Release);
        REQUESTED.store(0, Ordering::Release);
        ACTIVE_KEY.store(0, Ordering::Release);
        LAUNCHER_SHORTCUT_ENABLED.store(false, Ordering::Release);
        WINDOWS_KEY_GESTURE.store(WINDOWS_GESTURE_IDLE, Ordering::Release);
        TRACKED_MODIFIERS.store(0, Ordering::Release);
        ALT_TAB_ACTIVE.store(false, Ordering::Release);
        ALT_TAB_DELTA.store(0, Ordering::Release);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("superdesktop-win-e".into())
            .spawn(move || {
                WAKE_TASKBAR.with(|slot| {
                    let _ = slot.set(Box::new(wake));
                });
                let thread_id = unsafe { GetCurrentThreadId() };
                let mut message = MSG::default();
                // SAFETY: a no-remove peek creates this thread's message queue.
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
                let hook = match unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0)
                } {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!(
                            "Shell hotkey hook registration failed: {error}"
                        )));
                        return;
                    }
                };
                if ready_tx.send(Ok(thread_id)).is_err() {
                    let _ = unsafe { UnhookWindowsHookEx(hook) };
                    return;
                }
                loop {
                    let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
                    if result.0 <= 0 {
                        break;
                    }
                }
                let _ = unsafe { UnhookWindowsHookEx(hook) };
                ACTIVE_KEY.store(0, Ordering::Release);
                WINDOWS_KEY_GESTURE.store(WINDOWS_GESTURE_IDLE, Ordering::Release);
                TRACKED_MODIFIERS.store(0, Ordering::Release);
                ALT_TAB_ACTIVE.store(false, Ordering::Release);
                ALT_TAB_DELTA.store(0, Ordering::Release);
            })
            .map_err(|error| format!("Shell hotkey hook thread failed: {error}"))?;
        let thread_id = ready_rx
            .recv()
            .map_err(|_| "Shell hotkey hook startup channel closed".to_owned())??;
        Ok(Self {
            thread_id,
            worker: Some(worker),
        })
    }

    pub fn set_launcher_shortcut_enabled(&self, enabled: bool) {
        LAUNCHER_SHORTCUT_ENABLED.store(enabled, Ordering::Release);
    }

    /// Zero-based position for the latest `ActivateTaskbarItem` request.
    pub fn taskbar_item(&self) -> usize {
        TASKBAR_ITEM.load(Ordering::Acquire) as usize
    }

    pub fn take_requested(&self) -> Option<ShellHotkeyAction> {
        loop {
            let delta = ALT_TAB_DELTA.load(Ordering::Acquire);
            if delta != 0 {
                if ALT_TAB_DELTA
                    .compare_exchange(
                        delta,
                        delta - delta.signum(),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return Some(if delta > 0 {
                        ShellHotkeyAction::AltTabForward
                    } else {
                        ShellHotkeyAction::AltTabBackward
                    });
                }
                continue;
            }
            let pending = REQUESTED.load(Ordering::Acquire);
            if pending == 0 {
                return None;
            }
            let code = 1_u32 << pending.trailing_zeros();
            if REQUESTED
                .compare_exchange(
                    pending,
                    pending & !code,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                return ShellHotkeyAction::from_code(code);
            }
        }
    }
}

impl Drop for ShellHotkeys {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            eprintln!("SuperDesktop error [shell hotkeys]: hook thread panicked during shutdown");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static TEST_REQUEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_request_tests() -> MutexGuard<'static, ()> {
        match TEST_REQUEST_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    #[test]
    fn reducer_routes_supported_shell_keys_once_and_passes_unsupported_chords() {
        assert_eq!(
            reduce_shell_hotkey(VK_E, true, false, true, false, false, false, 0, false),
            (true, Some(ShellHotkeyAction::OpenExplorer), VK_E)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_E, true, false, true, false, false, false, VK_E, false),
            (true, None, VK_E)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_E, false, true, false, false, false, false, VK_E, false),
            (true, None, 0)
        );
        for (key, action) in [
            (VK_D, ShellHotkeyAction::ShowDesktop),
            (VK_SPACE, ShellHotkeyAction::CycleInput),
            (VK_S, ShellHotkeyAction::OpenSearch),
            (VK_TAB, ShellHotkeyAction::OpenTaskView),
            (VK_A, ShellHotkeyAction::OpenNetworkPower),
            (VK_N, ShellHotkeyAction::OpenNotifications),
        ] {
            assert_eq!(
                reduce_shell_hotkey(key, true, false, true, false, false, false, 0, false),
                (true, Some(action), key)
            );
        }
        assert_eq!(
            reduce_shell_hotkey(VK_SPACE, true, false, true, false, false, true, 0, false),
            (true, Some(ShellHotkeyAction::CycleInputPrevious), VK_SPACE)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_S, true, false, true, false, false, true, 0, false),
            (true, Some(ShellHotkeyAction::OpenScreenSnip), VK_S)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_S, true, false, true, false, false, true, VK_S, false),
            (true, None, VK_S)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_S, false, true, false, false, false, false, VK_S, false),
            (true, None, 0)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_S, true, false, true, true, false, true, 0, false),
            (false, None, 0)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_S, true, false, true, false, true, true, 0, false),
            (false, None, 0)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_D, true, false, true, true, false, false, 0, false),
            (false, None, 0)
        );
        assert_eq!(
            reduce_shell_hotkey(0x46, true, false, true, false, false, false, 0, false),
            (false, None, 0)
        );
    }

    #[test]
    fn tracked_modifier_state_survives_consumed_windows_and_shift_events() {
        let lwin = u32::from(VK_LWIN.0);
        let rshift = u32::from(VK_RSHIFT.0);
        let mut state = update_tracked_modifiers(0, lwin, true, false);
        assert_eq!(state, TRACKED_LWIN);
        state = update_tracked_modifiers(state, rshift, true, false);
        assert_eq!(state, TRACKED_LWIN | TRACKED_RSHIFT);
        assert_eq!(
            reduce_shell_hotkey(
                VK_S,
                true,
                false,
                state & TRACKED_LWIN != 0,
                false,
                false,
                state & TRACKED_RSHIFT != 0,
                0,
                false,
            ),
            (true, Some(ShellHotkeyAction::OpenScreenSnip), VK_S)
        );
        state = update_tracked_modifiers(state, rshift, false, true);
        state = update_tracked_modifiers(state, lwin, false, true);
        assert_eq!(state, 0);
    }

    #[test]
    fn launcher_shortcut_is_opt_in_and_consumes_only_the_captured_space_gesture() {
        let press = |windows, control, alt, shift, enabled| {
            reduce_shell_hotkey(VK_SPACE, true, false, windows, control, alt, shift, 0, enabled)
        };
        assert_eq!(press(false, true, true, false, false), (false, None, 0));
        assert_eq!(
            press(false, true, true, false, true),
            (true, Some(ShellHotkeyAction::OpenSearch), VK_SPACE)
        );
        assert_eq!(press(false, false, true, false, true), (false, None, 0));
        assert_eq!(press(false, true, true, true, true), (false, None, 0));
        assert_eq!(
            press(true, false, false, false, true),
            (true, Some(ShellHotkeyAction::CycleInput), VK_SPACE)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_SPACE, true, false, false, false, false, false, VK_SPACE, false),
            (true, None, VK_SPACE)
        );
        assert_eq!(
            reduce_shell_hotkey(VK_SPACE, false, true, false, false, false, false, VK_SPACE, false),
            (true, None, 0)
        );
    }

    #[test]
    fn standalone_windows_key_toggles_once_on_matching_release() {
        for (key, candidate) in [
            (u32::from(VK_LWIN.0), WINDOWS_GESTURE_CANDIDATE_LWIN),
            (u32::from(VK_RWIN.0), WINDOWS_GESTURE_CANDIDATE_RWIN),
        ] {
            assert_eq!(
                reduce_standalone_windows_key(key, true, false, false, WINDOWS_GESTURE_IDLE),
                (true, None, candidate)
            );
            assert_eq!(
                reduce_standalone_windows_key(key, true, false, false, candidate),
                (true, None, candidate),
                "repeat keydown must not emit or change eligibility"
            );
            assert_eq!(
                reduce_standalone_windows_key(key, false, true, false, candidate),
                (
                    true,
                    Some(ShellHotkeyAction::ToggleStart),
                    WINDOWS_GESTURE_IDLE
                )
            );
        }
    }

    #[test]
    fn windows_chords_cancel_trailing_start_for_supported_and_unsupported_keys() {
        let left = u32::from(VK_LWIN.0);
        let candidate =
            reduce_standalone_windows_key(left, true, false, false, WINDOWS_GESTURE_IDLE).2;
        let (consume, action, cancelled) =
            reduce_standalone_windows_key(VK_E, true, false, false, candidate);
        assert_eq!((consume, action), (false, None));
        assert_eq!(cancelled, WINDOWS_GESTURE_CANCELLED_LWIN);
        assert_eq!(
            reduce_shell_hotkey(VK_E, true, false, true, false, false, false, 0, false),
            (true, Some(ShellHotkeyAction::OpenExplorer), VK_E)
        );
        assert_eq!(
            reduce_standalone_windows_key(left, false, true, false, cancelled),
            (true, None, WINDOWS_GESTURE_IDLE)
        );

        let unsupported =
            reduce_standalone_windows_key(0x46, true, false, false, WINDOWS_GESTURE_CANDIDATE_LWIN);
        assert_eq!(unsupported, (false, None, WINDOWS_GESTURE_CANCELLED_LWIN));
        assert_eq!(
            reduce_shell_hotkey(0x46, true, false, true, false, false, false, 0, false),
            (false, None, 0)
        );
    }

    #[test]
    fn modified_dual_and_mismatched_windows_gestures_never_toggle() {
        let left = u32::from(VK_LWIN.0);
        let right = u32::from(VK_RWIN.0);
        assert_eq!(
            reduce_standalone_windows_key(left, true, false, true, WINDOWS_GESTURE_IDLE),
            (true, None, WINDOWS_GESTURE_CANCELLED_LWIN)
        );
        assert_eq!(
            reduce_standalone_windows_key(
                right,
                true,
                false,
                false,
                WINDOWS_GESTURE_CANDIDATE_LWIN
            ),
            (true, None, WINDOWS_GESTURE_CANCELLED_LWIN)
        );
        assert_eq!(
            reduce_standalone_windows_key(
                right,
                false,
                true,
                false,
                WINDOWS_GESTURE_CANCELLED_LWIN
            ),
            (true, None, WINDOWS_GESTURE_CANCELLED_LWIN)
        );
        assert_eq!(
            reduce_standalone_windows_key(0x70, false, true, false, WINDOWS_GESTURE_CANDIDATE_LWIN),
            (false, None, WINDOWS_GESTURE_CANDIDATE_LWIN)
        );
    }

    fn press(
        vk: u32,
        down: bool,
        windows: bool,
        state: BesideExplorerState,
    ) -> (BesideExplorerResult, Option<ShellHotkeyAction>, BesideExplorerState) {
        let held = KeyModifiers { windows, ..Default::default() };
        reduce_beside_explorer(vk, down, held, false, state)
    }

    #[test]
    fn windows_key_beside_explorer_opens_only_the_owned_start() {
        let win = u32::from(VK_LWIN.0);
        let (result, action, state) = press(win, true, false, Default::default());
        assert_eq!((result, action), (BesideExplorerResult::Pass, None));
        let (_, _, state) = press(win, true, true, state);
        let (result, action, state) = press(win, false, true, state);
        assert_eq!(result, BesideExplorerResult::MaskedRelease);
        assert_eq!(action, Some(ShellHotkeyAction::ToggleStart));
        assert_eq!(state, BesideExplorerState::default());
    }

    #[test]
    fn windows_shortcuts_stay_with_explorer_unless_they_belong_to_the_taskbar() {
        let win = u32::from(VK_LWIN.0);
        let down = press(win, true, false, Default::default()).2;
        // R, E, D, L, Tab and Left keep their Windows behavior.
        for key in [0x52, VK_E, VK_D, 0x4c, VK_TAB, 0x25] {
            let (result, action, state) = press(key, true, true, down);
            assert_eq!((result, action), (BesideExplorerResult::Pass, None), "{key:x}");
            let (result, action, _) = press(win, false, true, state);
            assert_eq!((result, action), (BesideExplorerResult::Pass, None), "{key:x}");
        }
        for (key, expected) in [
            (VK_S, ShellHotkeyAction::OpenSearch),
            (VK_A, ShellHotkeyAction::OpenNetworkPower),
            (VK_N, ShellHotkeyAction::OpenNotifications),
            (0x31, ShellHotkeyAction::ActivateTaskbarItem),
        ] {
            let (result, action, state) = press(key, true, true, down);
            assert_eq!((result, action), (BesideExplorerResult::Consume, Some(expected)));
            let (result, action, state) = press(key, true, true, state);
            assert_eq!((result, action), (BesideExplorerResult::Consume, None));
            let (result, _, state) = press(key, false, true, state);
            assert_eq!(result, BesideExplorerResult::Consume);
            let (result, action, _) = press(win, false, true, state);
            assert_eq!((result, action), (BesideExplorerResult::MaskedRelease, None));
        }
    }

    #[test]
    fn missed_release_on_the_secure_desktop_starts_a_new_gesture() {
        let win = u32::from(VK_LWIN.0);
        let down = press(win, true, false, Default::default()).2;
        let locked = press(0x4c, true, true, down).2;
        let again = press(win, true, false, locked).2;
        assert_eq!(
            press(win, false, true, again).1,
            Some(ShellHotkeyAction::ToggleStart)
        );
    }

    #[test]
    fn control_escape_opens_the_owned_start_and_number_keys_map_to_positions() {
        let held = KeyModifiers { control: true, ..Default::default() };
        let (result, action, _) = reduce_beside_explorer(
            u32::from(VK_ESCAPE.0),
            true,
            held,
            false,
            Default::default(),
        );
        assert_eq!(result, BesideExplorerResult::Consume);
        assert_eq!(action, Some(ShellHotkeyAction::ToggleStart));
        assert_eq!(taskbar_item_for_key(0x31), Some(0));
        assert_eq!(taskbar_item_for_key(0x39), Some(8));
        assert_eq!(taskbar_item_for_key(0x30), Some(9));
        assert_eq!(taskbar_item_for_key(0x41), None);
    }

    #[test]
    fn production_hook_is_shell_scoped_bounded_and_has_no_registerhotkey_fallback() {
        let source = include_str!("shell_hotkey.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        for required in [
            "SetWindowsHookExW(WH_KEYBOARD_LL",
            "CallNextHookEx",
            "PostThreadMessageW(self.thread_id, WM_QUIT",
            "UnhookWindowsHookEx",
            "catch_unwind(AssertUnwindSafe",
            "pending & !code",
            "ALT_TAB_DELTA",
            "ShellHotkeyAction::AltTabCommit",
            "WINDOWS_KEY_GESTURE",
            "reduce_standalone_windows_key",
            "ShellHotkeyAction::ToggleStart",
        ] {
            assert!(
                production.contains(required),
                "missing Win+E lifecycle token: {required}"
            );
        }
        assert!(!production.contains("RegisterHotKey"));
    }

    #[test]
    fn shell_hotkey_requests_wake_after_queueing_actions() {
        let _guard = lock_request_tests();
        REQUESTED.store(0, Ordering::Release);
        ALT_TAB_DELTA.store(0, Ordering::Release);
        let (wake, wakes) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            WAKE_TASKBAR.with(|slot| {
                let result = slot.set(Box::new(move || {
                    let _ = wake.try_send((
                        REQUESTED.load(Ordering::Acquire),
                        ALT_TAB_DELTA.load(Ordering::Acquire),
                    ));
                }));
                assert!(result.is_ok());
            });
            request(ShellHotkeyAction::ToggleStart);
            request(ShellHotkeyAction::AltTabForward);
        })
        .join()
        .unwrap();
        assert_eq!(
            wakes.try_recv().unwrap(),
            (ShellHotkeyAction::ToggleStart as u32, 0)
        );
        assert_eq!(
            REQUESTED.swap(0, Ordering::AcqRel),
            ShellHotkeyAction::ToggleStart as u32
        );
        assert_eq!(ALT_TAB_DELTA.swap(0, Ordering::AcqRel), 1);
    }

    #[test]
    fn alt_tab_queue_preserves_repeated_cycles_before_commit() {
        let _guard = lock_request_tests();
        REQUESTED.store(0, Ordering::Release);
        ALT_TAB_DELTA.store(0, Ordering::Release);
        request(ShellHotkeyAction::AltTabForward);
        request(ShellHotkeyAction::AltTabForward);
        request(ShellHotkeyAction::AltTabCommit);
        assert_eq!(ALT_TAB_DELTA.swap(0, Ordering::AcqRel), 2);
        assert_ne!(
            REQUESTED.load(Ordering::Acquire) & ShellHotkeyAction::AltTabCommit as u32,
            0
        );
        REQUESTED.store(0, Ordering::Release);
    }

    #[test]
    fn screen_snip_action_round_trips_through_the_bounded_queue() {
        let _guard = lock_request_tests();
        REQUESTED.store(0, Ordering::Release);
        request(ShellHotkeyAction::OpenScreenSnip);
        let code = REQUESTED.swap(0, Ordering::AcqRel);
        assert_eq!(code, ShellHotkeyAction::OpenScreenSnip as u32);
        assert_eq!(
            ShellHotkeyAction::from_code(code),
            Some(ShellHotkeyAction::OpenScreenSnip)
        );
    }

    #[test]
    fn start_toggle_action_round_trips_through_the_bounded_queue() {
        let _guard = lock_request_tests();
        REQUESTED.store(0, Ordering::Release);
        request(ShellHotkeyAction::ToggleStart);
        let code = REQUESTED.swap(0, Ordering::AcqRel);
        assert_eq!(code, ShellHotkeyAction::ToggleStart as u32);
        assert_eq!(
            ShellHotkeyAction::from_code(code),
            Some(ShellHotkeyAction::ToggleStart)
        );
    }

    #[test]
    fn screen_snip_activation_is_fixed_fallible_and_has_no_fallback() {
        let source = include_str!("shell_hotkey.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        let helper = source
            .split("pub fn open_screen_snipping_overlay")
            .nth(1)
            .and_then(|tail| tail.split("unsafe extern").next())
            .expect("screen snip helper");
        for required in [
            "ShellExecuteExW",
            "w!(\"ms-screenclip:///?source=HotKey\")",
            "SEE_MASK_FLAG_NO_UI",
            "recover_explorer_shell",
            "shutdown_trusted_explorer_shell",
            "SnipOverlayRootWindow",
            "Shell_TrayWnd",
            "clipboard_observation",
            "screen_snip_terminal_decision",
            "ScreenSnipCompletion::Captured",
            "ScreenSnipCompletion::Cancelled",
        ] {
            assert!(
                helper.contains(required),
                "missing fixed protocol contract: {required}"
            );
        }
        for forbidden in [
            "explorer.exe",
            "SnippingTool.exe",
            "IApplicationActivationManager",
            "ActivateApplication",
            "ActivateForProtocol",
            "CreateProcess",
            "keybd_event",
            "SendInput",
            "GlobalLock",
            "GetObjectW",
            "SetClipboardData",
        ] {
            assert!(
                !helper.contains(forbidden),
                "forbidden screen snip fallback: {forbidden}"
            );
        }
        for required in ["OpenClipboard", "GetClipboardData", "CloseClipboard"] {
            assert!(
                production.contains(required),
                "missing delayed-rendering handle fence: {required}"
            );
        }
    }

    #[test]
    fn clipboard_image_formats_and_sequence_define_completion() {
        assert!(!any_image_format_available([false, false, false]));
        assert!(any_image_format_available([true, false, false]));
        assert!(any_image_format_available([false, true, false]));
        assert!(any_image_format_available([false, false, true]));
        let baseline = ClipboardObservation {
            sequence: 41,
            image_advertised: true,
            image_materialized: true,
        };
        assert!(!clipboard_image_completed(baseline, baseline));
        assert!(!clipboard_image_completed(
            baseline,
            ClipboardObservation {
                sequence: 42,
                image_advertised: false,
                image_materialized: false,
            }
        ));
        assert!(!clipboard_image_completed(
            baseline,
            ClipboardObservation {
                sequence: 42,
                image_advertised: true,
                image_materialized: false,
            }
        ));
        assert!(clipboard_image_completed(
            baseline,
            ClipboardObservation {
                sequence: 42,
                image_advertised: true,
                image_materialized: true,
            }
        ));
    }

    #[test]
    fn screen_snip_terminal_distinguishes_capture_cancel_and_timeout() {
        let baseline = ClipboardObservation {
            sequence: 7,
            image_advertised: false,
            image_materialized: false,
        };
        let unchanged = baseline;
        let text_update = ClipboardObservation {
            sequence: 8,
            image_advertised: false,
            image_materialized: false,
        };
        let image_update = ClipboardObservation {
            sequence: 9,
            image_advertised: true,
            image_materialized: true,
        };
        assert_eq!(
            screen_snip_terminal_decision(baseline, unchanged, false, false, false),
            ScreenSnipTerminalDecision::Wait
        );
        assert_eq!(
            screen_snip_terminal_decision(baseline, text_update, true, false, false),
            ScreenSnipTerminalDecision::Wait
        );
        assert_eq!(
            screen_snip_terminal_decision(baseline, image_update, true, false, false),
            ScreenSnipTerminalDecision::Captured
        );
        assert_eq!(
            screen_snip_terminal_decision(baseline, unchanged, false, true, true),
            ScreenSnipTerminalDecision::Cancelled
        );
        assert_eq!(
            screen_snip_terminal_decision(baseline, unchanged, true, false, true),
            ScreenSnipTerminalDecision::TimedOut
        );
        assert_eq!(
            screen_snip_terminal_decision(baseline, text_update, true, false, true),
            ScreenSnipTerminalDecision::TimedOut
        );
    }
}
