use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use shell_provider_protocol::{
    NotificationHostResponse, NotificationMutation, NotificationSnapshot, Validate,
};

const MAX_CONSECUTIVE_RESTARTS: u8 = 3;
const RESTART_COOLDOWN: Duration = Duration::from_secs(10);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
/// A new host first reads the notifications that Windows already keeps.
const FIRST_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct NotificationClient {
    executable: PathBuf,
    child: Option<Child>,
    input: Option<ChildStdin>,
    responses: Option<Receiver<NotificationHostResponse>>,
    disconnected: Option<Arc<AtomicBool>>,
    wake: Option<async_channel::Sender<()>>,
    compatibility_enabled: bool,
    beside_explorer: bool,
    consecutive_failures: u8,
    retry_at: Option<Instant>,
    pending_snapshot: Option<PendingSnapshot>,
    conditional_snapshots: bool,
    connection_generation: u64,
}

#[derive(Clone, Copy)]
struct PendingSnapshot {
    deadline: Instant,
    known_generation: Option<u64>,
}

pub(crate) enum NotificationRefresh {
    Snapshot { snapshot: NotificationSnapshot, replace_host: bool },
    Unavailable,
}

pub(crate) struct NotificationPresentation {
    host: u64,
    generation: Option<u64>,
}

impl NotificationPresentation {
    pub(crate) fn new(host: u64, snapshot: Option<&NotificationSnapshot>) -> Self {
        Self { host, generation: snapshot.map(|snapshot| snapshot.generation) }
    }

    pub(crate) fn known_generation(&self, host: u64) -> Option<u64> {
        self.generation.filter(|_| self.host == host)
    }

    pub(crate) fn reconcile(
        &mut self,
        latest: &mut Option<NotificationSnapshot>,
        host: u64,
        snapshot: Option<NotificationSnapshot>,
    ) -> Option<NotificationRefresh> {
        if host < self.host {
            return None;
        }
        let Some(snapshot) = snapshot else {
            let had_generation = self.generation.take().is_some();
            let had_snapshot = latest.take().is_some();
            return (had_generation || had_snapshot).then_some(NotificationRefresh::Unavailable);
        };
        if snapshot.validate().is_err() {
            return None;
        }
        let replace_host = self.host != host;
        if !replace_host
            && (self.generation.is_some_and(|previous| snapshot.generation < previous)
                || (self.generation == Some(snapshot.generation)
                    && latest.as_ref() == Some(&snapshot)))
        {
            return None;
        }
        self.host = host;
        self.generation = Some(snapshot.generation);
        *latest = Some(snapshot.clone());
        Some(NotificationRefresh::Snapshot { snapshot, replace_host })
    }
}

impl NotificationClient {
    pub fn adjacent(compatibility_enabled: bool) -> Result<Self, &'static str> {
        let executable = std::env::current_exe()
            .map_err(|_| "notification-current-executable")?
            .parent()
            .ok_or("notification-no-binary-directory")?
            .join(format!("notification-area-host{}", std::env::consts::EXE_SUFFIX));
        Ok(Self {
            executable,
            child: None,
            input: None,
            responses: None,
            disconnected: None,
            wake: None,
            compatibility_enabled,
            beside_explorer: false,
            consecutive_failures: 0,
            retry_at: None,
            pending_snapshot: None,
            conditional_snapshots: true,
            connection_generation: 0,
        })
    }

    pub(crate) fn with_wake(mut self, wake: async_channel::Sender<()>) -> Self {
        self.wake = Some(wake);
        self
    }

    /// Collects tray icons while Explorer keeps its own tray window.
    pub(crate) fn beside_explorer(mut self, enabled: bool) -> Self {
        self.beside_explorer = enabled;
        self
    }

    /// Ends the host before the Windows taskbar takes its tray icons back.
    pub(crate) fn shutdown(&mut self) {
        self.reset();
    }

    pub(crate) fn connection_generation(&self) -> u64 {
        self.connection_generation
    }

    pub fn request(
        &mut self,
        request: &NotificationMutation,
        timeout: Duration,
    ) -> Result<NotificationHostResponse, &'static str> {
        let deadline = Instant::now() + timeout;
        if let Some(pending) = self.pending_snapshot {
            // Responses are ordered on the single pipe. A user action can
            // consume an outstanding snapshot only within its own budget.
            let waiting = pending
                .deadline
                .min(deadline)
                .saturating_duration_since(Instant::now());
            let previous = self.receive(waiting);
            if matches!(previous, Err("notification-response-timeout"))
                && Instant::now() < pending.deadline
            {
                return Err("notification-snapshot-pending");
            }
            if let Some(previous) = self.finish_snapshot(pending, previous) {
                previous?;
            }
            if Instant::now() >= deadline {
                return Err("notification-response-timeout");
            }
        }
        self.ensure_started()?;
        let result = self
            .send(request)
            .and_then(|()| self.receive(deadline.saturating_duration_since(Instant::now())));
        self.finish(result)
    }

    /// Progresses an outstanding periodic refresh without waiting on the UI thread.
    /// At most one snapshot can be on the wire at a time. An unchanged reply
    /// leaves the displayed snapshot in place without a presentation update.
    pub fn poll_snapshot(
        &mut self,
        refresh_due: bool,
        known_generation: Option<u64>,
    ) -> Option<Result<NotificationHostResponse, &'static str>> {
        if self
            .disconnected
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Some(self.finish(Err("notification-response-unavailable")));
        }
        if let Some(pending) = self.pending_snapshot {
            let result = match self.responses.as_ref().map(Receiver::try_recv) {
                Some(Ok(response)) => Ok(response),
                Some(Err(TryRecvError::Empty)) if Instant::now() < pending.deadline => return None,
                Some(Err(TryRecvError::Empty)) => Err("notification-response-timeout"),
                Some(Err(TryRecvError::Disconnected)) | None => {
                    Err("notification-response-unavailable")
                }
            };
            return self.finish_snapshot(pending, result);
        }
        if !refresh_due || !self.restart_allowed(Instant::now()) {
            return None;
        }
        let same_connection = self.child.is_some();
        if let Err(reason) = self.ensure_started() {
            return Some(Err(reason));
        }
        let known_generation =
            known_generation.filter(|_| same_connection && self.conditional_snapshots);
        let request = known_generation.map_or(NotificationMutation::Snapshot, |generation| {
            NotificationMutation::SnapshotSince { generation }
        });
        if let Err(reason) = self.send(&request) {
            return Some(self.finish(Err(reason)));
        }
        self.pending_snapshot = Some(PendingSnapshot {
            deadline: Instant::now()
                + if same_connection {
                    SNAPSHOT_TIMEOUT
                } else {
                    FIRST_SNAPSHOT_TIMEOUT
                },
            known_generation,
        });
        None
    }

    pub(crate) fn snapshot_deadline(&self) -> Option<Instant> {
        self.pending_snapshot.map(|pending| pending.deadline)
    }

    fn finish_snapshot(
        &mut self,
        pending: PendingSnapshot,
        result: Result<NotificationHostResponse, &'static str>,
    ) -> Option<Result<NotificationHostResponse, &'static str>> {
        let mut skip = false;
        if let Some(known_generation) = pending.known_generation {
            match &result {
                Ok(NotificationHostResponse::Accepted {
                    changed: false,
                    generation,
                }) if *generation == known_generation => {
                    skip = true;
                }
                Ok(NotificationHostResponse::Rejected(_)) => {
                    // Older hosts reject the conditional request. Keep the last
                    // snapshot and resume full requests on this connection.
                    self.conditional_snapshots = false;
                    skip = true;
                }
                _ => {}
            }
        }
        let result = self.finish(result);
        (!skip).then_some(result)
    }

    fn restart_allowed(&mut self, now: Instant) -> bool {
        if let Some(retry_at) = self.retry_at {
            if now < retry_at {
                return false;
            }
            self.retry_at = None;
            self.consecutive_failures = 0;
        }
        true
    }

    fn ensure_started(&mut self) -> Result<(), &'static str> {
        if self.child.is_some() {
            return Ok(());
        }
        if !self.restart_allowed(Instant::now()) {
            return Err("notification-restart-capacity");
        }
        self.start()
            .inspect_err(|_| self.record_failure(Instant::now()))
    }

    fn send(&mut self, request: &NotificationMutation) -> Result<(), &'static str> {
        let input = self
            .input
            .as_mut()
            .ok_or("notification-input-unavailable")?;
        serde_json::to_writer(&mut *input, request)
            .map_err(|_| "notification-request-serialize")?;
        input
            .write_all(b"\n")
            .and_then(|()| input.flush())
            .map_err(|_| "notification-request-write")
    }

    fn receive(&self, timeout: Duration) -> Result<NotificationHostResponse, &'static str> {
        self.responses
            .as_ref()
            .ok_or("notification-response-unavailable")?
            .recv_timeout(timeout)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "notification-response-timeout",
                mpsc::RecvTimeoutError::Disconnected => "notification-response-unavailable",
            })
    }

    fn finish(
        &mut self,
        result: Result<NotificationHostResponse, &'static str>,
    ) -> Result<NotificationHostResponse, &'static str> {
        self.pending_snapshot = None;
        if result.is_err() {
            self.record_failure(Instant::now());
            self.reset();
        } else {
            self.consecutive_failures = 0;
        }
        result
    }

    fn record_failure(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= MAX_CONSECUTIVE_RESTARTS {
            self.retry_at = Some(now + RESTART_COOLDOWN);
        }
    }

    pub fn dismiss_notification(
        &mut self,
        notification_id: String,
        expected_generation: u64,
        timeout: Duration,
    ) -> Result<NotificationSnapshot, &'static str> {
        self.mutate_and_snapshot(
            NotificationMutation::DismissNotification {
                notification_id,
                expected_generation,
            },
            timeout,
        )
    }

    pub fn clear_notifications(
        &mut self,
        expected_generation: u64,
        timeout: Duration,
    ) -> Result<NotificationSnapshot, &'static str> {
        self.mutate_and_snapshot(
            NotificationMutation::ClearNotifications {
                expected_generation,
            },
            timeout,
        )
    }

    fn mutate_and_snapshot(
        &mut self,
        mutation: NotificationMutation,
        timeout: Duration,
    ) -> Result<NotificationSnapshot, &'static str> {
        match self.request(&mutation, timeout)? {
            NotificationHostResponse::Accepted { .. } => {}
            NotificationHostResponse::Rejected(_) => return Err("notification-mutation-rejected"),
            _ => return Err("notification-mutation-terminal"),
        }
        match self.request(&NotificationMutation::Snapshot, timeout)? {
            NotificationHostResponse::Snapshot(snapshot) => Ok(snapshot),
            NotificationHostResponse::Rejected(_) => Err("notification-snapshot-rejected"),
            _ => Err("notification-snapshot-terminal"),
        }
    }

    fn start(&mut self) -> Result<(), &'static str> {
        if !self.executable.is_file() {
            return Err("notification-executable-missing");
        }
        let mut command = Command::new(&self.executable);
        if self.beside_explorer {
            command.arg("--taskbar-notifyicon");
        } else if self.compatibility_enabled {
            command.arg("--shell-notifyicon");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "notification-spawn")?;
        let Some(input) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("notification-stdin");
        };
        let Some(output) = child.stdout.take() else {
            drop(input);
            let _ = child.kill();
            let _ = child.wait();
            return Err("notification-stdout");
        };
        let (sender, receiver) = mpsc::channel();
        let disconnected = Arc::new(AtomicBool::new(false));
        let reader_disconnected = Arc::clone(&disconnected);
        let wake = self.wake.clone();
        std::thread::spawn(move || {
            read_responses(
                BufReader::new(output),
                sender,
                &reader_disconnected,
                wake.as_ref(),
            );
        });
        self.child = Some(child);
        self.input = Some(input);
        self.responses = Some(receiver);
        self.disconnected = Some(disconnected);
        self.conditional_snapshots = true;
        self.connection_generation = self.connection_generation.saturating_add(1);
        Ok(())
    }

    fn reset(&mut self) {
        self.input.take();
        self.responses.take();
        self.disconnected = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_responses(
    output: impl BufRead,
    responses: mpsc::Sender<NotificationHostResponse>,
    disconnected: &AtomicBool,
    wake: Option<&async_channel::Sender<()>>,
) {
    for line in output.lines() {
        let Ok(line) = line else { break };
        let Ok(response) = serde_json::from_str(&line) else {
            break;
        };
        if responses.send(response).is_err() {
            break;
        }
        if let Some(wake) = wake {
            let _ = wake.try_send(());
        }
    }
    // Publish the disconnect before waking so a pending snapshot can observe it.
    drop(responses);
    disconnected.store(true, Ordering::Release);
    if let Some(wake) = wake {
        let _ = wake.try_send(());
    }
}

impl Drop for NotificationClient {
    fn drop(&mut self) {
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_reader_signals_a_reply_and_disconnect() {
        let response = NotificationHostResponse::Accepted {
            changed: false,
            generation: 2,
        };
        let bytes = serde_json::to_vec(&response).unwrap();
        let (send_response, responses) = mpsc::channel();
        let (send_wake, wakes) = async_channel::unbounded();
        let disconnected = AtomicBool::new(false);
        read_responses(bytes.as_slice(), send_response, &disconnected, Some(&send_wake));
        assert_eq!(wakes.try_recv(), Ok(()));
        assert_eq!(responses.try_recv(), Ok(response));
        assert_eq!(wakes.try_recv(), Ok(()));
        assert_eq!(responses.try_recv(), Err(TryRecvError::Disconnected));
        assert!(disconnected.load(Ordering::Acquire));
        assert!(wakes.try_recv().is_err());
    }

    #[test]
    fn a_disconnect_is_reported_once_even_when_no_snapshot_is_due() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let disconnected = Arc::new(AtomicBool::new(false));
        client.disconnected = Some(Arc::clone(&disconnected));
        assert!(client.poll_snapshot(false, Some(2)).is_none());
        disconnected.store(true, Ordering::Release);
        assert_eq!(
            client.poll_snapshot(false, Some(2)),
            Some(Err("notification-response-unavailable"))
        );
        assert!(client.poll_snapshot(false, Some(2)).is_none());
        assert_eq!(client.consecutive_failures, 1);
    }

    #[test]
    fn a_closed_connection_does_not_present_its_buffered_reply() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let (sender, receiver) = mpsc::channel();
        sender
            .send(NotificationHostResponse::Rejected("buffered-reply".into()))
            .unwrap();
        client.responses = Some(receiver);
        client.disconnected = Some(Arc::new(AtomicBool::new(true)));
        client.pending_snapshot = Some(PendingSnapshot {
            deadline: Instant::now() + SNAPSHOT_TIMEOUT,
            known_generation: None,
        });
        assert_eq!(
            client.poll_snapshot(false, None),
            Some(Err("notification-response-unavailable"))
        );
        assert!(client.pending_snapshot.is_none());
    }

    #[test]
    fn notification_presentation_ignores_repeated_snapshots_and_accepts_restarted_hosts() {
        let snapshot = |generation| NotificationSnapshot {
            generation,
            icons: Vec::new(),
            notifications: Vec::new(),
            windows_events: Default::default(),
        };
        let mut latest = Some(snapshot(12));
        let mut presentation = NotificationPresentation::new(3, latest.as_ref());
        assert!(presentation.reconcile(&mut latest, 3, Some(snapshot(12))).is_none());
        assert!(presentation.reconcile(&mut latest, 3, Some(snapshot(11))).is_none());

        // A notification-center action can update its data before the next poll.
        latest = Some(snapshot(13));
        assert!(matches!(
            presentation.reconcile(&mut latest, 3, Some(snapshot(13))),
            Some(NotificationRefresh::Snapshot { replace_host: false, .. })
        ));
        assert!(matches!(
            presentation.reconcile(&mut latest, 3, None),
            Some(NotificationRefresh::Unavailable)
        ));
        assert!(latest.is_none());
        assert!(presentation.reconcile(&mut latest, 3, None).is_none());
        assert!(matches!(
            presentation.reconcile(&mut latest, 4, Some(snapshot(0))),
            Some(NotificationRefresh::Snapshot { replace_host: true, .. })
        ));
        assert_eq!(latest, Some(snapshot(0)));
        assert!(presentation.reconcile(&mut latest, 3, Some(snapshot(13))).is_none());

        // A synchronous action can restart the host between periodic polls.
        assert!(matches!(
            presentation.reconcile(&mut latest, 5, Some(snapshot(0))),
            Some(NotificationRefresh::Snapshot { replace_host: true, .. })
        ));
    }

    #[test]
    fn snapshots_remain_pending_without_blocking_the_ui_or_overlapping() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let (sender, receiver) = mpsc::channel();
        client.responses = Some(receiver);
        let deadline = Instant::now() + SNAPSHOT_TIMEOUT;
        client.pending_snapshot = Some(PendingSnapshot {
            deadline,
            known_generation: None,
        });
        assert!(client.poll_snapshot(true, None).is_none());
        assert_eq!(client.snapshot_deadline(), Some(deadline));
        assert_eq!(
            client.request(&NotificationMutation::Health, Duration::ZERO),
            Err("notification-snapshot-pending")
        );
        assert!(client.pending_snapshot.is_some());
        sender
            .send(NotificationHostResponse::Rejected("test-response".into()))
            .unwrap();
        assert_eq!(
            client.poll_snapshot(false, None),
            Some(Ok(NotificationHostResponse::Rejected(
                "test-response".into()
            )))
        );
        assert_eq!(client.snapshot_deadline(), None);
        client.pending_snapshot = Some(PendingSnapshot {
            deadline: Instant::now(),
            known_generation: None,
        });
        assert_eq!(
            client.poll_snapshot(false, None),
            Some(Err("notification-response-timeout"))
        );
        assert!(client.responses.is_none());
    }

    #[test]
    fn unchanged_and_legacy_replies_do_not_clear_the_presented_snapshot() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let (sender, receiver) = mpsc::channel();
        client.responses = Some(receiver);
        let pending = PendingSnapshot {
            deadline: Instant::now() + SNAPSHOT_TIMEOUT,
            known_generation: Some(0),
        };
        client.pending_snapshot = Some(pending);
        sender
            .send(NotificationHostResponse::Accepted {
                changed: false,
                generation: 0,
            })
            .unwrap();
        assert!(client.poll_snapshot(false, Some(0)).is_none());
        assert!(client.pending_snapshot.is_none());
        assert!(client.conditional_snapshots);

        client.pending_snapshot = Some(pending);
        sender
            .send(NotificationHostResponse::Rejected("unknown variant".into()))
            .unwrap();
        assert!(client.poll_snapshot(false, Some(0)).is_none());
        assert!(client.pending_snapshot.is_none());
        assert!(!client.conditional_snapshots);
    }

    #[test]
    fn a_full_restart_budget_cools_down_and_then_reopens() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let now = Instant::now();
        for _ in 0..MAX_CONSECUTIVE_RESTARTS {
            client.record_failure(now);
        }
        assert!(!client.restart_allowed(now));
        assert!(client.poll_snapshot(true, None).is_none());
        assert!(client.restart_allowed(now + RESTART_COOLDOWN));
        assert_eq!(client.consecutive_failures, 0);
    }

    #[test]
    fn compatibility_switch_is_explicit_and_never_enabled_by_preview_default() {
        let client = include_str!("notification_client.rs");
        let composition = include_str!("surface_runtime.rs");
        assert!(client.contains("if self.compatibility_enabled"));
        assert!(client.contains("command.arg(\"--shell-notifyicon\")"));
        assert!(composition.contains("SUPERDESKTOP_VERIFICATION_NOTIFYICON_COMPAT"));
        assert!(composition.contains("verification_surface.as_deref() == Some(\"taskbar\")"));
        assert!(composition.contains("shell || verification_notifyicon_compatibility"));
        assert!(!composition.contains("NotificationClient::adjacent(true)"));
        assert!(client.contains("MAX_CONSECUTIVE_RESTARTS"));
        assert!(client.contains("notification-restart-capacity"));
        assert!(composition.contains("notification-compatibility-handshake"));
        assert!(client.contains("NotificationMutation::DismissNotification"));
        assert!(client.contains("NotificationMutation::ClearNotifications"));
        assert!(client.contains("mutate_and_snapshot"));
        assert!(
            composition.contains("Ok(NotificationHostResponse::Health(health)) if health.healthy")
        );
    }
}
