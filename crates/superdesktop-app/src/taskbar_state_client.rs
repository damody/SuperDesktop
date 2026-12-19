use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shell_provider_protocol::{
    TaskbarStateHostRequest, TaskbarStateHostResponse, TaskbarStateSnapshot, TaskbarWindowState,
    Validate,
};

pub struct TaskbarStateClient {
    executable: PathBuf,
    child: Option<Child>,
    input: Option<ChildStdin>,
    stream: Option<Arc<Mutex<SnapshotStream>>>,
    retry_at: Instant,
    initial_deadline: Option<Instant>,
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
            .join("taskbar-state-host.exe");
        Ok(Self {
            executable,
            child: None,
            input: None,
            stream: None,
            retry_at: Instant::now(),
            initial_deadline: None,
        })
    }

    pub fn take_update(&mut self) -> Option<Result<TaskbarStateSnapshot, &'static str>> {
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
            return Some(Ok(snapshot));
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
            }
            if let Ok(mut stream) = reader_stream.lock() {
                stream.closed = true;
            }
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
    host_generation: u64,
    snapshot_generation: u64,
    windows: BTreeMap<(isize, u32), TaskbarWindowState>,
}

impl TaskbarStateReconciler {
    pub fn apply(&mut self, snapshot: TaskbarStateSnapshot) -> bool {
        if snapshot.validate().is_err()
            || snapshot.host_generation < self.host_generation
            || (snapshot.host_generation == self.host_generation
                && snapshot.snapshot_generation <= self.snapshot_generation)
        {
            return false;
        }
        if snapshot.host_generation != self.host_generation {
            self.windows.clear();
        }
        self.host_generation = snapshot.host_generation;
        self.snapshot_generation = snapshot.snapshot_generation;
        self.windows = snapshot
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
        true
    }

    pub fn windows(&self) -> &BTreeMap<(isize, u32), TaskbarWindowState> {
        &self.windows
    }

    pub fn provider_unavailable(&mut self) -> bool {
        let changed = !self.windows.is_empty();
        self.windows.clear();
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell_provider_protocol::{
        TaskbarAttentionState, TaskbarProgressState, TaskbarWindowIdentity,
    };

    fn snapshot(host: u64, generation: u64) -> TaskbarStateSnapshot {
        TaskbarStateSnapshot {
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
            }],
            overflowed: false,
        }
    }

    #[test]
    fn reconciler_rejects_stale_and_clears_across_restart() {
        let mut reconciler = TaskbarStateReconciler::default();
        assert!(reconciler.apply(snapshot(10, 2)));
        assert!(!reconciler.apply(snapshot(10, 1)));
        assert!(!reconciler.apply(snapshot(9, 99)));
        assert!(reconciler.apply(snapshot(11, 1)));
        assert_eq!(reconciler.windows().len(), 1);
        assert!(reconciler.provider_unavailable());
        assert!(!reconciler.provider_unavailable());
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
    #[ignore = "requires SUPERDESKTOP_TEST_TASKBAR_HOST pointing to the built Windows taskbar-state host"]
    fn real_host_resubscribes_after_disconnect() {
        fn wait_for_update(
            client: &mut TaskbarStateClient,
        ) -> Result<TaskbarStateSnapshot, &'static str> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(update) = client.take_update() {
                    return update;
                }
                assert!(Instant::now() < deadline, "taskbar host update timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let mut client = TaskbarStateClient::adjacent().unwrap();
        client.executable = std::fs::canonicalize(
            std::env::var_os("SUPERDESKTOP_TEST_TASKBAR_HOST").expect("matching real host path"),
        )
        .expect("resolve real taskbar host");
        let initial = wait_for_update(&mut client).expect("initial subscribed snapshot");
        let initial_pid = client.child.as_ref().unwrap().id();
        let input = client.input.as_mut().unwrap();
        serde_json::to_writer(&mut *input, &TaskbarStateHostRequest::Shutdown).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
        assert_eq!(
            wait_for_update(&mut client),
            Err("taskbar-state-stream-unavailable")
        );

        let mut reconciler = TaskbarStateReconciler::default();
        let initial_generation = initial.host_generation;
        assert!(reconciler.apply(initial));
        reconciler.provider_unavailable();
        let disconnected = Instant::now();
        assert_eq!(client.take_update(), None);
        let next = wait_for_update(&mut client).expect("snapshot from replacement host");
        assert_ne!(client.child.as_ref().unwrap().id(), initial_pid);
        assert!(next.host_generation > initial_generation);
        assert!(reconciler.apply(next));
        println!(
            "Replacement subscription delivered in {} ms after disconnect",
            disconnected.elapsed().as_millis()
        );
    }
}
