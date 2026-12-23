//! Linux taskbar-state provider: Unity LauncherEntry progress/urgency mapped
//! onto the task windows of the matching desktop entry.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use platform_win::common::launcher_entry::{self, LauncherEntryState};
use platform_win::common::taskbar::{OwnedTaskWindow, enumerate_task_windows};
use shell_provider_protocol::{
    TaskbarAttentionMode, TaskbarAttentionState, TaskbarProgressKind, TaskbarProgressState,
    TaskbarStateHostRequest, TaskbarStateHostResponse, TaskbarStateSnapshot,
    TaskbarWindowIdentity, TaskbarWindowState,
};

/// Progress is reported in thousandths.
const PROGRESS_SCALE: u64 = 1_000;
const ATTENTION_CADENCE_MS: u32 = 500;
const WINDOW_REFRESH: Duration = Duration::from_millis(500);

#[derive(Default)]
struct HostState {
    host_generation: u64,
    snapshot_generation: u64,
    next_observation_generation: u64,
    entries: Vec<LauncherEntryState>,
    observations: BTreeMap<(i64, u32), u64>,
    windows: Vec<TaskbarWindowState>,
    subscriber: Option<mpsc::SyncSender<()>>,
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
            ..Self::default()
        }
    }

    /// Recomputes per-window states; notifies the subscriber on change.
    fn reconcile(&mut self, task_windows: &[OwnedTaskWindow]) {
        let session_id = session_id();
        let mut windows = Vec::new();
        for window in task_windows {
            let Some(entry) = entry_for(&self.entries, &window.application_identity) else {
                continue;
            };
            let progress = entry.progress.map_or_else(TaskbarProgressState::none, |progress| TaskbarProgressState {
                kind: TaskbarProgressKind::Normal,
                completed: (progress * PROGRESS_SCALE as f64).round() as u64,
                total: PROGRESS_SCALE,
            });
            let attention = if entry.urgent && !window.foreground {
                TaskbarAttentionState {
                    mode: TaskbarAttentionMode::UntilForeground,
                    cadence_ms: ATTENTION_CADENCE_MS,
                    flashes_remaining: 0,
                    phase_on: true,
                    steady: false,
                }
            } else {
                TaskbarAttentionState::none()
            };
            if progress == TaskbarProgressState::none() && attention == TaskbarAttentionState::none() {
                continue;
            }
            let key = (window.hwnd_identity as i64, window.process_id.max(1));
            let observation_generation = *self.observations.entry(key).or_insert_with(|| {
                let generation = self.next_observation_generation;
                self.next_observation_generation += 1;
                generation
            });
            windows.push(TaskbarWindowState {
                identity: TaskbarWindowIdentity {
                    process_id: key.1,
                    session_id,
                    hwnd_identity: key.0,
                    observation_generation,
                },
                progress,
                attention,
                overlay: None,
            });
        }
        if windows != self.windows {
            self.windows = windows;
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.snapshot_generation = self.snapshot_generation.saturating_add(1).max(1);
        if let Some(subscriber) = &self.subscriber {
            let _ = subscriber.try_send(());
        }
    }

    fn snapshot(&self) -> TaskbarStateSnapshot {
        TaskbarStateSnapshot {
            host_generation: self.host_generation,
            snapshot_generation: self.snapshot_generation,
            windows: self.windows.clone(),
            badges: Vec::new(),
            overflowed: false,
        }
    }
}

fn session_id() -> u32 {
    platform_win::common::admission::probe_current_session().map_or(1, |probe| probe.process_session_id)
}

/// The entry whose desktop id names the window's desktop entry file.
fn entry_for<'a>(entries: &'a [LauncherEntryState], application_identity: &str) -> Option<&'a LauncherEntryState> {
    let file = application_identity.rsplit('/').next()?;
    entries.iter().find(|entry| entry.desktop_id == file)
}

fn write_response(output: &mut impl Write, response: &TaskbarStateHostResponse) -> io::Result<()> {
    serde_json::to_writer(&mut *output, response).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn stream_snapshots(state: Arc<Mutex<HostState>>, input: impl BufRead) -> io::Result<()> {
    let (dirty, updates) = mpsc::sync_channel(1);
    {
        let mut state = state.lock().map_err(|_| io::Error::other("taskbar state poisoned"))?;
        let _ = dirty.try_send(());
        state.subscriber = Some(dirty);
    }
    let write_state = Arc::clone(&state);
    let writer = std::thread::spawn(move || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        let mut sent_generation = 0;
        for () in updates {
            let snapshot = {
                let state = write_state.lock().map_err(|_| io::Error::other("taskbar state poisoned"))?;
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
            Ok(line) if matches!(serde_json::from_str(&line), Ok(TaskbarStateHostRequest::Shutdown)) => break,
            Err(_) => break,
            _ => {}
        }
    }
    state.lock().map_err(|_| io::Error::other("taskbar state poisoned"))?.subscriber.take();
    writer.join().map_err(|_| io::Error::other("taskbar writer panicked"))?
}

pub(crate) fn run() -> io::Result<()> {
    let state = Arc::new(Mutex::new(HostState::new()));
    let listener_state = Arc::clone(&state);
    std::thread::Builder::new()
        .name("taskbar-launcher-entry".into())
        .spawn(move || {
            let _ = launcher_entry::listen(|entries| {
                let windows = enumerate_task_windows().unwrap_or_default();
                if let Ok(mut state) = listener_state.lock() {
                    state.entries = entries.to_vec();
                    state.reconcile(&windows);
                }
            });
        })?;
    // Window focus and lifetime change without LauncherEntry signals.
    let refresh_state = Arc::clone(&state);
    std::thread::Builder::new().name("taskbar-window-refresh".into()).spawn(move || {
        loop {
            std::thread::sleep(WINDOW_REFRESH);
            let has_entries = refresh_state.lock().is_ok_and(|state| !state.entries.is_empty());
            if !has_entries {
                continue;
            }
            let windows = enumerate_task_windows().unwrap_or_default();
            if let Ok(mut state) = refresh_state.lock() {
                state.reconcile(&windows);
            }
        }
    })?;
    let stdin = io::stdin();
    let mut input = stdin.lock();
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<TaskbarStateHostRequest>(&line).ok() {
            Some(TaskbarStateHostRequest::Subscribe) => return stream_snapshots(Arc::clone(&state), input),
            Some(TaskbarStateHostRequest::Snapshot) => state
                .lock()
                .map(|state| TaskbarStateHostResponse::Snapshot(state.snapshot()))
                .unwrap_or(TaskbarStateHostResponse::InvalidRequest),
            Some(TaskbarStateHostRequest::Health) => state
                .lock()
                .map(|state| TaskbarStateHostResponse::Health {
                    host_generation: state.host_generation,
                    provider_available: true,
                })
                .unwrap_or(TaskbarStateHostResponse::InvalidRequest),
            Some(TaskbarStateHostRequest::Shutdown) => {
                return write_response(&mut io::stdout().lock(), &TaskbarStateHostResponse::Shutdown);
            }
            None => TaskbarStateHostResponse::InvalidRequest,
        };
        write_response(&mut io::stdout().lock(), &response)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(identity: isize, application: &str, foreground: bool) -> OwnedTaskWindow {
        OwnedTaskWindow {
            hwnd_identity: identity,
            process_id: 10,
            window_identity: format!("win:10:{identity:x}"),
            application_identity: application.into(),
            title: "t".into(),
            visible: true,
            tool_window: false,
            cloaked: false,
            owned_transient: false,
            minimized: false,
            foreground,
        }
    }

    #[test]
    fn launcher_entries_map_to_matching_windows() {
        let (dirty, updates) = mpsc::sync_channel(1);
        let mut state = HostState::new();
        state.subscriber = Some(dirty);
        state.entries = vec![LauncherEntryState {
            desktop_id: "firefox.desktop".into(),
            progress: Some(0.25),
            count: None,
            urgent: true,
        }];
        let windows = [
            window(1, "/usr/share/applications/firefox.desktop", false),
            window(2, "/usr/share/applications/firefox.desktop", true),
            window(3, "/usr/share/applications/other.desktop", false),
        ];
        state.reconcile(&windows);
        assert_eq!(updates.try_recv(), Ok(()));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.windows.len(), 2);
        assert_eq!(snapshot.windows[0].progress.completed, 250);
        assert_eq!(snapshot.windows[0].attention.mode, TaskbarAttentionMode::UntilForeground);
        assert_eq!(snapshot.windows[1].attention, TaskbarAttentionState::none());
        state.reconcile(&windows);
        assert_eq!(updates.try_recv(), Err(mpsc::TryRecvError::Empty));
    }
}
