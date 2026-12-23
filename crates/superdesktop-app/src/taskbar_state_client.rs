use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

use shell_provider_protocol::{
    TaskbarApplicationBadge, TaskbarStateHostRequest, TaskbarStateHostResponse, TaskbarStateSnapshot, TaskbarWindowState,
    Validate,
};

pub struct TaskbarStateClient {
    executable: PathBuf,
    child: Option<Child>,
    input: Option<ChildStdin>,
    stream: Option<Arc<Mutex<SnapshotStream>>>,
    connection_id: u64,
    retry_at: Instant,
    initial_deadline: Option<Instant>,
    wake: SyncSender<()>,
    activity: Receiver<()>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TaskbarStateUpdate {
    connection_id: u64,
    snapshot: TaskbarStateSnapshot,
}

#[derive(Default)]
struct SnapshotStream {
    latest: Option<TaskbarStateSnapshot>,
    closed: bool,
}

impl TaskbarStateClient {
    pub fn adjacent() -> Result<Self, &'static str> {
        let executable = std::env::current_exe()
            .map_err(|_| "taskbar-state-current-executable")?
            .parent()
            .ok_or("taskbar-state-no-binary-directory")?
            .join(format!("taskbar-state-host{}", std::env::consts::EXE_SUFFIX));
        // A pending notification covers every snapshot written to the latest slot.
        let (wake, activity) = mpsc::sync_channel(1);
        Ok(Self {
            executable,
            child: None,
            input: None,
            stream: None,
            connection_id: 0,
            retry_at: Instant::now(),
            initial_deadline: None,
            wake,
            activity,
        })
    }

    pub fn wake_handle(&self) -> SyncSender<()> {
        self.wake.clone()
    }

    fn next_deadline(&self) -> Option<Instant> {
        if self.child.is_none() {
            Some(self.retry_at)
        } else {
            self.initial_deadline
        }
    }

    pub fn wait_for_activity(&self) {
        if let Some(deadline) = self.next_deadline() {
            let _ = self
                .activity
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        } else {
            let _ = self.activity.recv();
        }
    }

    pub fn take_update(&mut self) -> Option<Result<TaskbarStateUpdate, &'static str>> {
        let now = Instant::now();
        if self.child.is_none() {
            if now < self.retry_at {
                return None;
            }
            if let Err(error) = self.start() {
                return Some(Err(error));
            }
            self.initial_deadline = Some(now + Duration::from_secs(2));
        }
        let (closed, snapshot) = self
            .stream
            .as_ref()
            .and_then(|stream| {
                let mut stream = stream.lock().ok()?;
                Some((stream.closed, stream.latest.take()))
            })
            .unwrap_or((true, None));
        if !closed && let Some(snapshot) = snapshot {
            self.initial_deadline = None;
            return Some(Ok(TaskbarStateUpdate {
                connection_id: self.connection_id,
                snapshot,
            }));
        }
        if closed
            || self
                .initial_deadline
                .is_some_and(|deadline| now >= deadline)
        {
            self.reset();
            self.retry_at = now + Duration::from_secs(1);
            return Some(Err("taskbar-state-stream-unavailable"));
        }
        None
    }

    fn start(&mut self) -> Result<(), &'static str> {
        self.retry_at = Instant::now() + Duration::from_secs(1);
        let connection_id = self
            .connection_id
            .checked_add(1)
            .ok_or("taskbar-state-connection-limit")?;
        if !self.executable.is_file() {
            return Err("taskbar-state-executable-missing");
        }
        let mut child = Command::new(&self.executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "taskbar-state-spawn")?;
        let Some(mut input) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("taskbar-state-stdin");
        };
        let Some(output) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("taskbar-state-stdout");
        };
        let stream = Arc::new(Mutex::new(SnapshotStream::default()));
        let reader_stream = Arc::clone(&stream);
        let wake = self.wake_handle();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(TaskbarStateHostResponse::Snapshot(snapshot)) = serde_json::from_str(&line)
                else {
                    break;
                };
                if snapshot.validate().is_err() {
                    break;
                }
                let Ok(mut stream) = reader_stream.lock() else {
                    break;
                };
                stream.latest = Some(snapshot);
                let _ = wake.try_send(());
            }
            if let Ok(mut stream) = reader_stream.lock() {
                stream.closed = true;
            }
            let _ = wake.try_send(());
        });
        if serde_json::to_writer(&mut input, &TaskbarStateHostRequest::Subscribe).is_err()
            || input.write_all(b"\n").and_then(|()| input.flush()).is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err("taskbar-state-subscribe");
        }
        self.child = Some(child);
        self.input = Some(input);
        self.stream = Some(stream);
        self.connection_id = connection_id;
        Ok(())
    }

    fn reset(&mut self) {
        if let Some(mut input) = self.input.take() {
            let _ = serde_json::to_writer(&mut input, &TaskbarStateHostRequest::Shutdown);
            let _ = input.write_all(b"\n").and_then(|()| input.flush());
        }
        self.stream.take();
        self.initial_deadline = None;
        if let Some(mut child) = self.child.take() {
            for _ in 0..10 {
                if child.try_wait().ok().flatten().is_some() {
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for TaskbarStateClient {
    fn drop(&mut self) {
        self.reset();
    }
}

#[derive(Default)]
pub struct TaskbarStateReconciler {
    connection_id: u64,
    host_generation: u64,
    snapshot_generation: u64,
    windows: BTreeMap<(isize, u32), TaskbarWindowState>,
    badges: Vec<TaskbarApplicationBadge>,
}

impl TaskbarStateReconciler {
    /// Accept a newer snapshot and report whether the displayed window state changed.
    pub fn apply(&mut self, update: TaskbarStateUpdate) -> bool {
        let TaskbarStateUpdate {
            connection_id,
            snapshot,
        } = update;
        // The pipe identifies the child. Its reported wall-clock generation can
        // go backward when Windows corrects its clock between hosts.
        if snapshot.validate().is_err()
            || connection_id < self.connection_id
            || (connection_id == self.connection_id
                && (snapshot.host_generation != self.host_generation
                    || snapshot.snapshot_generation <= self.snapshot_generation))
        {
            return false;
        }
        self.connection_id = connection_id;
        self.host_generation = snapshot.host_generation;
        self.snapshot_generation = snapshot.snapshot_generation;
        let windows = snapshot
            .windows
            .into_iter()
            .map(|state| {
                (
                    (
                        state.identity.hwnd_identity as isize,
                        state.identity.process_id,
                    ),
                    state,
                )
            })
            .collect();
        if self.windows == windows && self.badges == snapshot.badges {
            return false;
        }
        self.windows = windows;
        self.badges = snapshot.badges;
        true
    }

    pub fn windows(&self) -> &BTreeMap<(isize, u32), TaskbarWindowState> {
        &self.windows
    }

    pub fn badges(&self) -> &[TaskbarApplicationBadge] {
        &self.badges
    }

    pub fn provider_unavailable(&mut self) -> bool {
        let changed = !self.windows.is_empty() || !self.badges.is_empty();
        self.windows.clear();
        self.badges.clear();
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell_provider_protocol::{
        TaskbarAttentionState, TaskbarProgressKind, TaskbarProgressState, TaskbarWindowIdentity,
    };

    fn update(connection_id: u64, host: u64, generation: u64) -> TaskbarStateUpdate {
        let snapshot = TaskbarStateSnapshot {
            host_generation: host,
            snapshot_generation: generation,
            windows: vec![TaskbarWindowState {
                identity: TaskbarWindowIdentity {
                    process_id: 4,
                    session_id: 1,
                    hwnd_identity: 8,
                    observation_generation: 1,
                },
                progress: TaskbarProgressState::none(),
                attention: TaskbarAttentionState::none(),
                overlay: None,
            }],
            badges: Vec::new(),
            overflowed: false,
        };
        TaskbarStateUpdate {
            connection_id,
            snapshot,
        }
    }

    #[test]
    fn reconciler_rejects_stale_and_clears_across_restart() {
        let mut reconciler = TaskbarStateReconciler::default();
        assert!(reconciler.apply(update(1, 10, 2)));
        assert!(!reconciler.apply(update(1, 10, 1)));
        assert!(!reconciler.apply(update(1, 11, 99)));
        let mut replacement = update(2, 9, 1);
        replacement.snapshot.windows[0].identity.hwnd_identity = 12;
        assert!(reconciler.apply(replacement));
        assert!(!reconciler.apply(update(1, 10, 3)));
        assert_eq!(reconciler.windows().len(), 1);
        assert!(reconciler.windows().contains_key(&(12, 4)));
        assert!(reconciler.provider_unavailable());
        assert!(!reconciler.provider_unavailable());
    }

    #[test]
    fn reconciler_skips_identical_windows_and_still_advances_generation() {
        let mut reconciler = TaskbarStateReconciler::default();
        let mut empty = update(1, 10, 1);
        empty.snapshot.windows.clear();
        assert!(!reconciler.apply(empty));
        assert!(!reconciler.provider_unavailable());
        assert!(reconciler.apply(update(1, 10, 2)));
        assert!(!reconciler.apply(update(1, 10, 4)));
        let mut stale = update(1, 10, 3);
        stale.snapshot.windows.clear();
        assert!(!reconciler.apply(stale));
        assert_eq!(reconciler.windows().len(), 1);
        let mut progress = update(1, 10, 5);
        progress.snapshot.windows[0].progress.kind = TaskbarProgressKind::Indeterminate;
        assert!(reconciler.apply(progress));
        assert_eq!(reconciler.windows()[&(8, 4)].progress.kind, TaskbarProgressKind::Indeterminate);
        assert!(reconciler.provider_unavailable());
        assert!(!reconciler.provider_unavailable());
        assert!(reconciler.apply(update(2, 9, 1)));
    }

    #[test]
    fn unavailable_host_retries_after_cooldown() {
        let mut client = TaskbarStateClient::adjacent().unwrap();
        client.executable.push("missing.exe");
        assert_eq!(
            client.take_update(),
            Some(Err("taskbar-state-executable-missing"))
        );
        assert_eq!(client.take_update(), None);
        client.retry_at = Instant::now();
        assert_eq!(
            client.take_update(),
            Some(Err("taskbar-state-executable-missing"))
        );
    }

    #[test]
    fn provider_stop_can_wake_a_waiting_client() {
        let mut client = TaskbarStateClient::adjacent().unwrap();
        client.retry_at = Instant::now() + Duration::from_secs(10);
        let wake = client.wake_handle();
        let (ready, started) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready.send(()).unwrap();
            client.wait_for_activity();
            let _ = finished.send(());
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        wake.try_send(()).unwrap();
        done.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    #[ignore = "requires SUPERDESKTOP_TEST_TASKBAR_HOST pointing to the built Windows taskbar-state host"]
    fn real_host_resubscribes_after_disconnect() {
        fn wait_for_update(
            client: &mut TaskbarStateClient,
        ) -> Result<TaskbarStateUpdate, &'static str> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(update) = client.take_update() {
                    return update;
                }
                let now = Instant::now();
                assert!(now < deadline, "taskbar host update timed out");
                let next = client
                    .next_deadline()
                    .map_or(deadline, |next| next.min(deadline));
                let _ = client.activity.recv_timeout(next.saturating_duration_since(now));
            }
        }

        let mut client = TaskbarStateClient::adjacent().unwrap();
        client.executable = std::fs::canonicalize(
            std::env::var_os("SUPERDESKTOP_TEST_TASKBAR_HOST").expect("matching real host path"),
        )
        .expect("resolve real taskbar host");
        let initial = wait_for_update(&mut client).expect("initial subscribed snapshot");
        assert!(client.next_deadline().is_none());
        let _ = client.activity.try_recv();
        let initial_pid = client.child.as_ref().unwrap().id();
        let child = client.child.as_mut().unwrap();
        child.kill().expect("terminate test-owned taskbar host");
        child.wait().expect("reap test-owned taskbar host");
        client
            .activity
            .recv_timeout(Duration::from_secs(2))
            .expect("pipe reader signalled disconnect after the initial deadline was cleared");
        assert_eq!(
            wait_for_update(&mut client),
            Err("taskbar-state-stream-unavailable")
        );

        let mut reconciler = TaskbarStateReconciler::default();
        let initial_connection = initial.connection_id;
        reconciler.apply(initial);
        assert_eq!(reconciler.connection_id, initial_connection);
        reconciler.provider_unavailable();
        let disconnected = Instant::now();
        assert_eq!(client.take_update(), None);
        let next = wait_for_update(&mut client).expect("snapshot from replacement host");
        assert_ne!(client.child.as_ref().unwrap().id(), initial_pid);
        assert!(next.connection_id > initial_connection);
        let next_connection = next.connection_id;
        reconciler.apply(next);
        assert_eq!(reconciler.connection_id, next_connection);
        println!(
            "Replacement subscription delivered in {} ms after disconnect",
            disconnected.elapsed().as_millis()
        );
    }
}
