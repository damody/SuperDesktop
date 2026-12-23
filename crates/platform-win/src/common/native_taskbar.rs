//! Reversible ownership of the Windows taskbar while Explorer keeps running.
//!
//! Taskbar mode hides Explorer's taskbars and leaves its desktop, file windows
//! and Shell services alone. The user's own taskbar mode is written to disk
//! before it changes, so the guardian can restore it after a crash.

// SAFETY: every HWND comes from a live enumeration and is used only for bounded
// messages or show/hide requests after its owner was matched to the inbox
// Explorer. Event hooks are installed and removed on the same worker thread.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::size_of,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HWND, LPARAM, RECT,
        WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM,
    },
    System::{
        Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        SystemInformation::GetWindowsDirectoryW,
        Threading::{
            CreateEventW, CreateMutexW, GetCurrentThreadId, OpenEventW, OpenProcess, ReleaseMutex,
            SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        Shell::{
            ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
        },
        WindowsAndMessaging::{
            ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, EVENT_OBJECT_SHOW, FindWindowExW, GetMessageW, GetWindowThreadProcessId,
            HWND_TOPMOST, IsWindowVisible, KillTimer, MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SetTimer, SetWindowPos,
            ShowWindowAsync, WINEVENT_OUTOFCONTEXT, WM_QUIT, WM_TIMER,
        },
    },
};
use windows::core::{PCWSTR, PWSTR, w};

const PRIMARY_CLASS: PCWSTR = w!("Shell_TrayWnd");
const SECONDARY_CLASS: PCWSTR = w!("Shell_SecondaryTrayWnd");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("SuperDesktop");
const STATE_FILE: &str = "native-taskbar-state.txt";
const RESTORE_ATTEMPTS: u32 = 20;
const RECHECK_MS: u32 = 1_000;
/// Exists while a taskbar-mode run keeps the Windows taskbar hidden.
const OWNER_NAME: &str = "Local\\SuperDesktop.NativeTaskbar.Owner";
/// Held while the taskbar mode is saved or restored.
const CHANGE_NAME: &str = "Local\\SuperDesktop.NativeTaskbar.Change";
const CHANGE_WAIT_MS: u32 = 10_000;

/// Marks a running owner. Windows removes the mark when its process ends.
struct OwnerMark(HANDLE);

impl OwnerMark {
    fn create(name: &str) -> Option<Self> {
        // SAFETY: zero-terminated name; the handle belongs to the returned value.
        unsafe { CreateEventW(None, true, false, PCWSTR(wide(name).as_ptr())) }
            .ok()
            .map(Self)
    }

    fn exists(name: &str) -> bool {
        // SAFETY: as above; the opened handle is closed when the value is dropped.
        unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(wide(name).as_ptr())) }
            .map(Self)
            .is_ok()
    }
}

impl Drop for OwnerMark {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A guardian can still restore the previous run while a new one starts.
struct ChangeLock(HANDLE);

impl ChangeLock {
    fn acquire(name: &str, wait_ms: u32) -> Option<Self> {
        // SAFETY: zero-terminated name; the handle is closed below or on drop. An
        // abandoned mutex also belongs to this thread.
        unsafe {
            let mutex = CreateMutexW(None, false, PCWSTR(wide(name).as_ptr())).ok()?;
            let result = WaitForSingleObject(mutex, wait_ms);
            if result == WAIT_OBJECT_0 || result == WAIT_ABANDONED {
                return Some(Self(mutex));
            }
            let _ = CloseHandle(mutex);
        }
        None
    }
}

impl Drop for ChangeLock {
    fn drop(&mut self) {
        // SAFETY: the current thread acquired this mutex.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn inbox_explorer_path() -> Option<String> {
    let mut buffer = [0_u16; 1_024];
    // SAFETY: the buffer is writable for its complete length.
    let length = unsafe { GetWindowsDirectoryW(Some(&mut buffer)) } as usize;
    (length != 0 && length < buffer.len())
        .then(|| format!("{}\\explorer.exe", String::from_utf16_lossy(&buffer[..length])))
}

fn process_path(process_id: u32) -> Option<String> {
    // SAFETY: the query-only handle is closed on this path.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let mut path = vec![0_u16; 32_768];
        let mut length = path.len() as u32;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        queried.ok()?;
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }
}

fn owner_process(hwnd: HWND) -> u32 {
    let mut process_id = 0;
    // SAFETY: query-only lookup with local output storage.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process_id)) };
    process_id
}

/// Remembers which live processes are the inbox Explorer, so periodic checks do
/// not reopen the same processes.
#[derive(Default)]
struct ExplorerProcesses(RefCell<HashMap<u32, bool>>);

impl ExplorerProcesses {
    fn owns(&self, hwnd: HWND) -> bool {
        let process_id = owner_process(hwnd);
        if process_id == 0 {
            return false;
        }
        *self
            .0
            .borrow_mut()
            .entry(process_id)
            .or_insert_with(|| {
                process_path(process_id)
                    .zip(inbox_explorer_path())
                    .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(&expected))
            })
    }
}

fn windows_of_class(class: PCWSTR) -> Vec<HWND> {
    let mut found = Vec::new();
    let mut previous = None;
    // A bounded walk avoids an endless loop if Windows changes the Z order.
    while found.len() < 64 {
        // SAFETY: class is static and terminated; the previous HWND is only a cursor.
        let Ok(hwnd) = (unsafe { FindWindowExW(None, previous, class, PCWSTR::null()) }) else {
            break;
        };
        if hwnd.0.is_null() || found.contains(&hwnd) {
            break;
        }
        found.push(hwnd);
        previous = Some(hwnd);
    }
    found
}

fn primary_taskbar_with(explorer: &ExplorerProcesses) -> Option<HWND> {
    windows_of_class(PRIMARY_CLASS)
        .into_iter()
        .find(|hwnd| explorer.owns(*hwnd))
}

fn taskbars_with(explorer: &ExplorerProcesses) -> Vec<HWND> {
    primary_taskbar_with(explorer)
        .into_iter()
        .chain(
            windows_of_class(SECONDARY_CLASS)
                .into_iter()
                .filter(|hwnd| explorer.owns(*hwnd)),
        )
        .collect()
}

/// Explorer's primary taskbar, excluding compatibility windows of other processes.
pub(super) fn explorer_taskbar() -> Option<HWND> {
    primary_taskbar_with(&ExplorerProcesses::default())
}

pub fn explorer_taskbar_present() -> bool {
    explorer_taskbar().is_some()
}

/// Lets the application behind a clicked tray icon open its menu or window in
/// front. Windows grants this only from the process that received the click.
pub fn allow_foreground_handoff() {
    // SAFETY: grants a one-time foreground right for the current user input.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

/// At sign-in Explorer must become the Shell before another tray window exists.
/// Two consecutive observations are required because its taskbar appears while
/// Explorer is still starting.
pub fn wait_for_explorer_taskbar(limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    if explorer_taskbar_present() {
        return true;
    }
    let mut seen = false;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        let present = explorer_taskbar_present();
        if present && seen {
            return true;
        }
        seen = present;
    }
    false
}

fn appbar_data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    }
}

fn read_state(hwnd: HWND) -> u32 {
    let mut data = appbar_data(hwnd);
    // SAFETY: APPBARDATA is initialized local storage.
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) as u32 }
}

fn write_state(hwnd: HWND, state: u32) {
    let mut data = appbar_data(hwnd);
    data.lParam = LPARAM(state as isize);
    // SAFETY: APPBARDATA is initialized local storage.
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut data) };
}

fn state_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("SuperDesktop").join(STATE_FILE))
}

fn parse_state(text: &str) -> Option<u32> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|state| *state <= (ABS_AUTOHIDE | ABS_ALWAYSONTOP))
}

/// A record left by an interrupted run describes the user's mode. Explorer's
/// current mode is then the auto-hide state set by that run.
fn remember_state(hwnd: HWND) -> Result<u32, &'static str> {
    let path = state_path().ok_or("native-taskbar-state-directory")?;
    if let Some(state) = std::fs::read_to_string(&path).ok().and_then(|text| parse_state(&text)) {
        return Ok(state);
    }
    let state = read_state(hwnd);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "native-taskbar-state-directory")?;
    }
    std::fs::write(&path, state.to_string()).map_err(|_| "native-taskbar-state-write")?;
    Ok(state)
}

fn hide_visible(explorer: &ExplorerProcesses) -> bool {
    let mut changed = false;
    for hwnd in taskbars_with(explorer) {
        // SAFETY: the HWND was just matched to Explorer. The asynchronous request
        // cannot block this process when Explorer is busy.
        unsafe {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
                changed = true;
            }
        }
    }
    changed
}

/// Shows Explorer's taskbars with the user's saved mode. Safe to repeat, and a
/// no-op when no taskbar-mode run left a record.
pub fn restore_native_taskbar() -> bool {
    let _change = ChangeLock::acquire(CHANGE_NAME, CHANGE_WAIT_MS);
    if OwnerMark::exists(OWNER_NAME) {
        // A newer run already uses the saved mode and restores it when it ends.
        return false;
    }
    let Some(path) = state_path() else {
        return false;
    };
    let Some(state) = std::fs::read_to_string(&path).ok().and_then(|text| parse_state(&text)) else {
        return false;
    };
    let explorer = ExplorerProcesses::default();
    let taskbars = taskbars_with(&explorer);
    let Some(primary) = taskbars.first().copied() else {
        // A later Explorer start reads its own saved mode. Keep the record until
        // a taskbar exists that can accept the original value.
        return false;
    };
    for hwnd in taskbars {
        // SAFETY: the HWND was just matched to Explorer.
        unsafe {
            let _ = ShowWindowAsync(hwnd, SW_SHOWNA);
        }
    }
    // Explorer can drop a mode change while it handles the returned taskbar and
    // the released appbars. Keep the record until the mode is observed, so the
    // guardian repeats an incomplete restore.
    let mut stable = 0;
    for _ in 0..RESTORE_ATTEMPTS {
        if read_state(primary) == state {
            stable += 1;
            if stable == 3 {
                break;
            }
        } else {
            stable = 0;
            write_state(primary, state);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if stable == 0 {
        return false;
    }
    let _ = std::fs::remove_file(path);
    // Applications registered while Explorer was hidden add their icons again.
    let _ = super::notify_icon_compat::broadcast_taskbar_created();
    true
}

thread_local! {
    static WATCHED_EXPLORER: ExplorerProcesses = ExplorerProcesses::default();
    static WATCHED_PRIMARY: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "system" fn taskbar_shown(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    if object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        WATCHED_EXPLORER.with(|explorer| {
            if taskbars_with(explorer).contains(&hwnd) {
                hide_visible(explorer);
            }
        });
    });
}

fn watch(
    generation: &AtomicU32,
    stopped: &AtomicBool,
    primary: isize,
    wake: &dyn Fn(),
    ready: &mpsc::SyncSender<u32>,
) {
    let mut message = MSG::default();
    WATCHED_PRIMARY.set(primary);
    // SAFETY: the hook and timer belong to this thread and are removed below.
    // Event callbacks run while this thread retrieves messages.
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(taskbar_shown),
            owner_process(HWND(primary as _)),
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        let mut hook = Some(hook);
        let timer = SetTimer(None, 0, RECHECK_MS, None);
        if ready.send(GetCurrentThreadId()).is_err() {
            stopped.store(true, Ordering::Release);
        }
        while !stopped.load(Ordering::Acquire) && GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if message.message != WM_TIMER {
                DispatchMessageW(&message);
                continue;
            }
            WATCHED_EXPLORER.with(|explorer| {
                let Some(current) = primary_taskbar_with(explorer) else {
                    return;
                };
                if current.0 as isize != WATCHED_PRIMARY.get() {
                    // Explorer restarted. Its taskbar starts visible, and every
                    // appbar registration of the previous process is gone.
                    WATCHED_PRIMARY.set(current.0 as isize);
                    write_state(current, ABS_AUTOHIDE);
                    if let Some(old) = hook.take() {
                        let _ = UnhookWinEvent(old);
                    }
                    hook = Some(SetWinEventHook(
                        EVENT_OBJECT_SHOW,
                        EVENT_OBJECT_SHOW,
                        None,
                        Some(taskbar_shown),
                        owner_process(current),
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    ));
                    generation.fetch_add(1, Ordering::AcqRel);
                    wake();
                }
                hide_visible(explorer);
            });
        }
        let _ = KillTimer(None, timer);
        if let Some(hook) = hook {
            let _ = UnhookWinEvent(hook);
        }
    }
}

/// Keeps Explorer's taskbars hidden until dropped.
pub struct NativeTaskbarLease {
    generation: Arc<AtomicU32>,
    stopped: Arc<AtomicBool>,
    thread_id: u32,
    worker: RefCell<Option<JoinHandle<()>>>,
    owner: RefCell<Option<OwnerMark>>,
}

impl NativeTaskbarLease {
    /// `wake` runs on the watcher thread after Explorer was replaced.
    pub fn acquire(wake: impl Fn() + Send + 'static) -> Result<Self, &'static str> {
        let explorer = ExplorerProcesses::default();
        let primary = primary_taskbar_with(&explorer).ok_or("native-taskbar-not-found")?;
        let change = ChangeLock::acquire(CHANGE_NAME, CHANGE_WAIT_MS)
            .ok_or("native-taskbar-restore-pending")?;
        let owner = OwnerMark::create(OWNER_NAME).ok_or("native-taskbar-owner")?;
        remember_state(primary)?;
        drop(change);
        let generation = Arc::new(AtomicU32::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::sync_channel(1);
        let worker = {
            let (generation, stopped) = (Arc::clone(&generation), Arc::clone(&stopped));
            let primary = primary.0 as isize;
            std::thread::Builder::new()
                .name("superdesktop-native-taskbar".into())
                .spawn(move || watch(&generation, &stopped, primary, &wake, &ready))
                .map_err(|_| "native-taskbar-watcher")?
        };
        let thread_id = started.recv().map_err(|_| "native-taskbar-watcher")?;
        let lease = Self {
            generation,
            stopped,
            thread_id,
            worker: RefCell::new(Some(worker)),
            owner: RefCell::new(Some(owner)),
        };
        // Auto-hide makes Explorer release its own strip of the work area.
        write_state(primary, ABS_AUTOHIDE);
        hide_visible(&explorer);
        Ok(lease)
    }

    /// Stops hiding and restores the user's taskbar. Repeated calls do nothing.
    pub fn release(&self) {
        let Some(worker) = self.worker.borrow_mut().take() else {
            return;
        };
        self.stopped.store(true, Ordering::Release);
        // SAFETY: this only wakes the watcher thread owned by this lease.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let _ = worker.join();
        self.owner.borrow_mut().take();
        restore_native_taskbar();
    }

    /// Changes whenever a new Explorer process replaced the previous one.
    pub fn explorer_generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }
}

impl Drop for NativeTaskbarLease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Gives the hidden tray compatibility window the visible taskbar's rectangle.
/// Applications use that window to position their tray menus.
pub fn place_compatibility_taskbar(left: i32, top: i32, width: i32, height: i32) -> bool {
    let explorer = ExplorerProcesses::default();
    windows_of_class(PRIMARY_CLASS)
        .into_iter()
        .filter(|hwnd| {
            super::notify_icon_compat::is_compatibility_window(*hwnd) && !explorer.owns(*hwnd)
        })
        .any(|hwnd| {
            // SAFETY: the marked window is the hidden tray host of this product.
            unsafe {
                SetWindowPos(hwnd, Some(HWND_TOPMOST), left, top, width, height, SWP_NOACTIVATE)
            }
            .is_ok()
        })
}

pub(super) fn rect_of(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: query-only with local output storage.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect) }
        .ok()
        .filter(|()| rect.right > rect.left && rect.bottom > rect.top)
        .map(|()| rect)
}

fn startup_command(executable: &str) -> String {
    format!("\"{executable}\" --taskbar")
}

/// Starts taskbar mode at every sign-in of the current user.
pub fn register_taskbar_startup() -> Result<(), &'static str> {
    let executable = std::env::current_exe().map_err(|_| "taskbar-startup-executable")?;
    let command = wide(&startup_command(
        executable.to_str().ok_or("taskbar-startup-path-encoding")?,
    ));
    // SAFETY: the value data is a live terminated UTF-16 string of the given size.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            (command.len() * size_of::<u16>()) as u32,
        )
    };
    (status == ERROR_SUCCESS)
        .then_some(())
        .ok_or("taskbar-startup-register")
}

pub fn unregister_taskbar_startup() -> Result<(), &'static str> {
    // SAFETY: removes only this product's named value.
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE) };
    (status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND)
        .then_some(())
        .ok_or("taskbar-startup-unregister")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_waits_for_a_change_and_sees_only_a_running_owner() {
        let name = |part: &str| format!("Local\\SuperDesktop.Test.{}.{part}", std::process::id());
        let (owner, change) = (name("Owner"), name("Change"));
        assert!(!OwnerMark::exists(&owner));
        let first = OwnerMark::create(&owner).unwrap();
        let second = OwnerMark::create(&owner).unwrap();
        drop(first);
        assert!(OwnerMark::exists(&owner));
        drop(second);
        assert!(!OwnerMark::exists(&owner));

        let held = ChangeLock::acquire(&change, 0).unwrap();
        let other = change.clone();
        assert!(
            std::thread::spawn(move || ChangeLock::acquire(&other, 0).is_none())
                .join()
                .unwrap()
        );
        drop(held);
        assert!(
            std::thread::spawn(move || ChangeLock::acquire(&change, 0).is_some())
                .join()
                .unwrap()
        );
    }

    #[test]
    fn saved_state_accepts_only_documented_taskbar_modes() {
        assert_eq!(parse_state("0"), Some(0));
        assert_eq!(parse_state(" 1\r\n"), Some(ABS_AUTOHIDE));
        assert_eq!(parse_state("3"), Some(ABS_AUTOHIDE | ABS_ALWAYSONTOP));
        assert_eq!(parse_state("4"), None);
        assert_eq!(parse_state(""), None);
    }

    #[test]
    fn startup_command_quotes_the_executable_and_selects_taskbar_mode() {
        assert_eq!(
            startup_command("C:\\Program Files\\SuperDesktop\\superdesktop-app.exe"),
            "\"C:\\Program Files\\SuperDesktop\\superdesktop-app.exe\" --taskbar"
        );
    }

    #[test]
    fn only_explorer_windows_are_treated_as_native_taskbars() {
        let explorer = ExplorerProcesses::default();
        for hwnd in taskbars_with(&explorer) {
            let path = process_path(owner_process(hwnd)).unwrap_or_default();
            assert!(path.to_ascii_lowercase().ends_with("\\explorer.exe"), "{path}");
        }
        assert!(!explorer.owns(HWND::default()));
    }
}
