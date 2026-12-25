use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

use shell_provider_protocol::{
    SystemStatusCommandTerminal, SystemStatusHostRequest, SystemStatusHostResponse,
    SystemStatusSnapshot, Validate,
};

const MAX_RESTART_ATTEMPTS: u8 = 3;

pub struct SystemStatusClient {
    executable: PathBuf,
    child: Option<Child>,
    input: Option<ChildStdin>,
    responses: Option<Receiver<SystemStatusHostResponse>>,
    disconnected: Option<Arc<AtomicBool>>,
    disconnect_wake: Option<SyncSender<()>>,
}

impl SystemStatusClient {
    pub fn adjacent() -> Result<Self, &'static str> {
        let executable = std::env::var_os("SUPERDESKTOP_SYSTEM_STATUS_HOST")
            .map(PathBuf::from)
            .unwrap_or(
                std::env::current_exe()
                    .map_err(|_| "status-current-executable")?
                    .parent()
                    .ok_or("status-no-binary-directory")?
                    .join(format!("system-status-host{}", std::env::consts::EXE_SUFFIX)),
            );
        Ok(Self::with_executable(executable))
    }

    pub fn with_executable(executable: PathBuf) -> Self {
        Self {
            executable,
            child: None,
            input: None,
            responses: None,
            disconnected: None,
            disconnect_wake: None,
        }
    }

    pub(crate) fn with_disconnect_wake(mut self, wake: SyncSender<()>) -> Self {
        self.disconnect_wake = Some(wake);
        self
    }

    pub(crate) fn retire_disconnected(&mut self) -> bool {
        if self
            .disconnected
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            self.reset();
            return true;
        }
        false
    }

    pub fn request(
        &mut self,
        request: &SystemStatusHostRequest,
        timeout: Duration,
    ) -> Result<SystemStatusHostResponse, &'static str> {
        if self.child.is_none()
            && let Err(error) = self.start(timeout)
        {
            self.reset();
            return Err(error);
        }
        let result = self.send(request, timeout);
        if result.is_err() {
            self.reset();
        }
        result
    }

    fn start(&mut self, timeout: Duration) -> Result<(), &'static str> {
        if !self.executable.is_file() {
            return Err("status-executable-missing");
        }
        let mut child = Command::new(&self.executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "status-spawn")?;
        let Some(input) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("status-stdin");
        };
        let Some(output) = child.stdout.take() else {
            drop(input);
            let _ = child.kill();
            let _ = child.wait();
            return Err("status-stdout");
        };
        let (sender, receiver) = mpsc::channel();
        // Retired readers can finish after a new connection starts.
        let disconnected = Arc::new(AtomicBool::new(false));
        let reader_disconnected = Arc::clone(&disconnected);
        let wake = self.disconnect_wake.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(response) = serde_json::from_str::<SystemStatusHostResponse>(&line) else {
                    break;
                };
                if sender.send(response).is_err() {
                    break;
                }
            }
            drop(sender);
            reader_disconnected.store(true, Ordering::Release);
            if let Some(wake) = wake {
                let _ = wake.try_send(());
            }
        });
        self.child = Some(child);
        self.input = Some(input);
        self.responses = Some(receiver);
        self.disconnected = Some(disconnected);
        match self.send(&SystemStatusHostRequest::Handshake, timeout)? {
            SystemStatusHostResponse::Handshake {
                protocol_major: 1,
                max_frame_bytes,
                max_pending_commands,
                ..
            } if max_frame_bytes <= shell_provider_protocol::MAX_FRAME_BYTES
                && max_pending_commands > 0 =>
            {
                Ok(())
            }
            _ => {
                self.reset();
                Err("status-handshake-invalid")
            }
        }
    }

    fn send(
        &mut self,
        request: &SystemStatusHostRequest,
        timeout: Duration,
    ) -> Result<SystemStatusHostResponse, &'static str> {
        request.validate().map_err(|_| "status-request-invalid")?;
        let input = self.input.as_mut().ok_or("status-input-unavailable")?;
        serde_json::to_writer(&mut *input, request).map_err(|error| {
            if error.is_io() {
                "status-request-write"
            } else {
                "status-request-serialize"
            }
        })?;
        input
            .write_all(b"\n")
            .and_then(|()| input.flush())
            .map_err(|_| "status-request-write")?;
        self.responses
            .as_ref()
            .ok_or("status-response-unavailable")?
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "status-response-timeout",
                mpsc::RecvTimeoutError::Disconnected => "status-response-unavailable",
            })
    }

    fn reset(&mut self) {
        self.disconnected.take();
        self.input.take();
        self.responses.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SystemStatusClient {
    fn drop(&mut self) {
        self.reset();
    }
}

#[derive(Clone, Debug, Default)]
pub struct StatusReconciler {
    current: Option<SystemStatusSnapshot>,
    terminals: BTreeMap<String, SystemStatusCommandTerminal>,
    restart_attempts: u8,
}

impl StatusReconciler {
    pub fn snapshot(&self) -> Option<&SystemStatusSnapshot> {
        self.current.as_ref()
    }

    pub fn apply(&mut self, response: SystemStatusHostResponse) -> bool {
        match response {
            SystemStatusHostResponse::Snapshot(snapshot) => self.apply_snapshot(snapshot),
            SystemStatusHostResponse::Terminal(terminal) => self.apply_terminal(terminal),
            _ => false,
        }
    }

    pub fn provider_unavailable(&mut self) -> bool {
        let changed = self.current.take().is_some();
        self.restart_attempts = self.restart_attempts.saturating_add(1);
        changed
    }

    pub fn restart_allowed(&self) -> bool {
        self.restart_attempts < MAX_RESTART_ATTEMPTS
    }

    #[cfg(test)]
    pub fn terminal(&self, correlation_id: &str) -> Option<&SystemStatusCommandTerminal> {
        self.terminals.get(correlation_id)
    }

    fn apply_snapshot(&mut self, snapshot: SystemStatusSnapshot) -> bool {
        if snapshot.validate().is_err() {
            return false;
        }
        let accepted = self.current.as_ref().is_none_or(|current| {
            snapshot.host_generation > current.host_generation
                || (snapshot.host_generation == current.host_generation
                    && snapshot.snapshot_generation > current.snapshot_generation)
        });
        if accepted {
            if self
                .current
                .as_ref()
                .is_none_or(|current| snapshot.host_generation > current.host_generation)
            {
                self.terminals.clear();
                self.restart_attempts = 0;
            }
            self.current = Some(snapshot);
        }
        accepted
    }

    fn apply_terminal(&mut self, terminal: SystemStatusCommandTerminal) -> bool {
        if terminal.validate().is_err() || self.terminals.contains_key(&terminal.correlation_id) {
            return false;
        }
        if self
            .current
            .as_ref()
            .is_none_or(|snapshot| snapshot.host_generation != terminal.host_generation)
        {
            return false;
        }
        self.terminals
            .insert(terminal.correlation_id.clone(), terminal);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shell_provider_protocol::{
        AudioStatus, ClockCalendarStatus, InputProfile, InputProfileKind, InputStatus,
        NetworkStatus, PowerStatus, StatusAvailability, SystemStatusTerminalKind,
    };

    #[test]
    #[ignore = "runs the native system status host as a private child"]
    fn real_status_host_restarts_after_disconnect() {
        let executable = std::env::var_os("SUPERDESKTOP_TEST_STATUS_HOST")
            .map(PathBuf::from)
            .expect("path to system-status-host.exe");
        let (wake, activity) = mpsc::sync_channel(1);
        let mut client = SystemStatusClient::with_executable(executable)
            .with_disconnect_wake(wake);
        let request = SystemStatusHostRequest::Snapshot;
        let timeout = Duration::from_secs(3);
        assert!(matches!(
            client.request(&request, timeout),
            Ok(SystemStatusHostResponse::Snapshot(_))
        ));
        let child = client.child.as_mut().expect("the live fixture host");
        let retired = child.id();
        child.kill().expect("terminate the fixture host");
        child.wait().expect("collect the fixture host");
        activity.recv_timeout(timeout).expect("signal the fixture host pipe close");
        assert!(client.retire_disconnected());
        assert!(client.child.is_none());
        assert!(!client.retire_disconnected());
        assert!(matches!(
            client.request(&request, timeout),
            Ok(SystemStatusHostResponse::Snapshot(_))
        ));
        assert_ne!(client.child.as_ref().unwrap().id(), retired);
        assert!(!client.retire_disconnected());

        let child = client.child.as_mut().expect("the replacement host");
        child.kill().expect("terminate the replacement host");
        child.wait().expect("collect the replacement host");
        assert_eq!(client.request(&request, timeout), Err("status-request-write"));
    }

    fn snapshot(host: u64, generation: u64) -> SystemStatusSnapshot {
        SystemStatusSnapshot {
            host_generation: host,
            snapshot_generation: generation,
            network: StatusAvailability::Available(NetworkStatus {
                connected: true,
                internet: true,
                display_name: "network".into(),
                wifi: StatusAvailability::Unavailable {
                    reason: "fixture".into(),
                },
            }),
            audio: StatusAvailability::Available(AudioStatus {
                endpoint_id: "audio".into(),
                volume_percent: 20,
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

    #[test]
    fn stale_restart_and_duplicate_terminal_are_fail_closed() {
        let mut reconciler = StatusReconciler::default();
        assert!(reconciler.apply(SystemStatusHostResponse::Snapshot(snapshot(1, 2))));
        assert!(!reconciler.apply(SystemStatusHostResponse::Snapshot(snapshot(1, 1))));
        let terminal = SystemStatusCommandTerminal {
            correlation_id: "c".into(),
            host_generation: 1,
            observed_snapshot_generation: Some(2),
            terminal: SystemStatusTerminalKind::Observed,
            message: String::new(),
        };
        assert!(reconciler.apply(SystemStatusHostResponse::Terminal(terminal.clone())));
        assert!(!reconciler.apply(SystemStatusHostResponse::Terminal(terminal)));
        assert!(reconciler.provider_unavailable());
        assert!(reconciler.snapshot().is_none());
        assert!(reconciler.apply(SystemStatusHostResponse::Snapshot(snapshot(2, 1))));
        assert!(reconciler.terminal("c").is_none());
    }

    #[test]
    fn restart_attempts_are_bounded_until_a_new_full_snapshot() {
        let mut reconciler = StatusReconciler::default();
        for _ in 0..MAX_RESTART_ATTEMPTS {
            reconciler.provider_unavailable();
        }
        assert!(!reconciler.restart_allowed());
        assert!(reconciler.apply(SystemStatusHostResponse::Snapshot(snapshot(9, 1))));
        assert!(reconciler.restart_allowed());
    }

    #[test]
    fn accepted_wifi_terminal_never_advances_or_fakes_an_observed_snapshot() {
        let mut reconciler = StatusReconciler::default();
        assert!(reconciler.apply(SystemStatusHostResponse::Snapshot(snapshot(3, 7))));
        assert!(reconciler.apply(SystemStatusHostResponse::Terminal(
            SystemStatusCommandTerminal {
                correlation_id: "wifi-connect".into(),
                host_generation: 3,
                observed_snapshot_generation: None,
                terminal: SystemStatusTerminalKind::Accepted,
                message: "awaiting authoritative snapshot".into(),
            }
        )));
        assert_eq!(reconciler.snapshot().unwrap().snapshot_generation, 7);
        assert_eq!(
            reconciler.terminal("wifi-connect").unwrap().terminal,
            SystemStatusTerminalKind::Accepted
        );
    }
}
