//! Linux counterpart of `platform-win::common::shell_hotkey`.
//!
//! Wayland forbids global key grabs, and GNOME owns the Super key on X11 as
//! well. Shell shortcuts therefore arrive over a per-user Unix socket
//! (`$XDG_RUNTIME_DIR/superdesktop/shell.sock`): the desktop environment's
//! custom shortcuts run `superdesktop-app --shell-action <name>`, which calls
//! [`send_shell_action`].

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::util;

static REQUESTED: AtomicU32 = AtomicU32::new(0);
static ALT_TAB_DELTA: AtomicI32 = AtomicI32::new(0);
static LAUNCHER_SHORTCUT_ENABLED: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenSnipCompletion {
    Captured,
    Cancelled,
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

    /// Command-line / socket name of an action.
    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenExplorer => "open-explorer",
            Self::ShowDesktop => "show-desktop",
            Self::CycleInput => "cycle-input",
            Self::OpenSearch => "search",
            Self::OpenTaskView => "task-view",
            Self::OpenNetworkPower => "network-power",
            Self::OpenNotifications => "notifications",
            Self::CycleInputPrevious => "cycle-input-previous",
            Self::AltTabForward => "alt-tab-forward",
            Self::AltTabBackward => "alt-tab-backward",
            Self::AltTabCommit => "alt-tab-commit",
            Self::AltTabCancel => "alt-tab-cancel",
            Self::OpenScreenSnip => "screen-snip",
            Self::ToggleStart => "toggle-start",
            Self::ActivateTaskbarItem => "activate-taskbar-item",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        (0..15).filter_map(|bit| Self::from_code(1 << bit)).find(|action| action.name() == name)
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
        action => {
            REQUESTED.fetch_or(action as u32, Ordering::AcqRel);
        }
    }
}

pub fn socket_path() -> PathBuf {
    util::runtime_dir().join("superdesktop").join("shell.sock")
}

/// Sends one action to the running SuperDesktop. Used by the command line.
pub fn send_shell_action(action: ShellHotkeyAction) -> Result<(), String> {
    let mut stream = UnixStream::connect(socket_path()).map_err(|error| format!("connect: {error}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|error| error.to_string())?;
    writeln!(stream, "{}", action.name()).map_err(|error| format!("send: {error}"))
}

/// Uses the desktop's interactive area screenshot tool.
pub fn open_screen_snipping_overlay() -> Result<ScreenSnipCompletion, String> {
    let attempts: [(&str, &[&str]); 3] = [
        ("gnome-screenshot", &["--area", "--clipboard"]),
        ("spectacle", &["--region", "--background", "--copy-image"]),
        ("flameshot", &["gui"]),
    ];
    for (program, arguments) in attempts {
        if util::which(program).is_none() {
            continue;
        }
        let status = util::gui_command(program)
            .args(arguments)
            .status()
            .map_err(|error| format!("{program}: {error}"))?;
        return Ok(if status.success() {
            ScreenSnipCompletion::Captured
        } else {
            ScreenSnipCompletion::Cancelled
        });
    }
    Err("no screenshot tool (gnome-screenshot, spectacle or flameshot) is installed".into())
}

pub struct ShellHotkeys {
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl ShellHotkeys {
    pub fn start() -> Result<Self, String> {
        Self::start_with_wake(|| {})
    }

    /// `wake` runs on the socket thread after each queued action. It must
    /// return promptly without blocking.
    pub fn start_with_wake(wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let path = socket_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("socket directory: {error}"))?;
        }
        // A stale socket from a crashed run is replaced; a live owner is
        // already excluded by the session owner lock.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(|error| format!("bind: {error}"))?;
        listener.set_nonblocking(true).map_err(|error| error.to_string())?;
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker = std::thread::Builder::new()
            .name("superdesktop-shell-actions".into())
            .spawn(move || serve(listener, &worker_stopped, &wake))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            stopped,
            worker: Some(worker),
        })
    }

    pub fn set_launcher_shortcut_enabled(&self, enabled: bool) {
        LAUNCHER_SHORTCUT_ENABLED.store(enabled, Ordering::Release);
    }

    /// A forwarded action carries no position, so it selects the first item.
    pub fn taskbar_item(&self) -> usize {
        0
    }

    pub fn start_beside_explorer(wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        Self::start_with_wake(wake)
    }

    pub fn take_requested(&self) -> Option<ShellHotkeyAction> {
        loop {
            let delta = ALT_TAB_DELTA.load(Ordering::Acquire);
            if delta != 0 {
                if ALT_TAB_DELTA
                    .compare_exchange(delta, delta - delta.signum(), Ordering::AcqRel, Ordering::Acquire)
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
                .compare_exchange(pending, pending & !code, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return ShellHotkeyAction::from_code(code);
            }
        }
    }
}

fn serve(listener: UnixListener, stopped: &AtomicBool, wake: &dyn Fn()) {
    while !stopped.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                for line in BufReader::new(stream).lines().take(16).map_while(Result::ok) {
                    if let Some(action) = ShellHotkeyAction::from_name(line.trim()) {
                        request(action);
                        wake();
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

impl Drop for ShellHotkeys {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = std::fs::remove_file(socket_path());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_round_trip() {
        for bit in 0..14 {
            let action = ShellHotkeyAction::from_code(1 << bit).unwrap();
            assert_eq!(ShellHotkeyAction::from_name(action.name()), Some(action));
        }
        assert_eq!(ShellHotkeyAction::from_name("nope"), None);
    }

    #[test]
    fn requests_are_drained_one_at_a_time() {
        let hotkeys = ShellHotkeys { stopped: Arc::new(AtomicBool::new(true)), worker: None };
        while hotkeys.take_requested().is_some() {}
        request(ShellHotkeyAction::ToggleStart);
        request(ShellHotkeyAction::OpenExplorer);
        request(ShellHotkeyAction::AltTabForward);
        assert_eq!(hotkeys.take_requested(), Some(ShellHotkeyAction::AltTabForward));
        assert_eq!(hotkeys.take_requested(), Some(ShellHotkeyAction::OpenExplorer));
        assert_eq!(hotkeys.take_requested(), Some(ShellHotkeyAction::ToggleStart));
        assert_eq!(hotkeys.take_requested(), None);
        std::mem::forget(hotkeys);
    }
}
