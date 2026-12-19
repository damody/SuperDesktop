use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use shell_provider_protocol::{
    NotificationHostResponse, NotificationMutation, NotificationSnapshot, Validate,
};

const MAX_CONSECUTIVE_RESTARTS: u8 = 3;
const RESTART_COOLDOWN: Duration = Duration::from_secs(10);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

pub struct NotificationClient {
    executable: PathBuf,
    child: Option<Child>,
    input: Option<ChildStdin>,
    responses: Option<Receiver<NotificationHostResponse>>,
    compatibility_enabled: bool,
    consecutive_failures: u8,
    retry_at: Option<Instant>,
    snapshot_deadline: Option<Instant>,
    connection_generation: u64,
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
            return self.generation.take().map(|_| NotificationRefresh::Unavailable);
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
            .join("notification-area-host.exe");
        Ok(Self {
            executable,
            child: None,
            input: None,
            responses: None,
            compatibility_enabled,
            consecutive_failures: 0,
            retry_at: None,
            snapshot_deadline: None,
            connection_generation: 0,
        })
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
        if let Some(pending_until) = self.snapshot_deadline {
            // Responses are ordered on the single pipe. A user action can
            // consume an outstanding snapshot only within its own budget.
            let waiting = pending_until
                .min(deadline)
                .saturating_duration_since(Instant::now());
            let previous = self.receive(waiting);
            if matches!(previous, Err("notification-response-timeout"))
                && Instant::now() < pending_until
            {
                return Err("notification-snapshot-pending");
            }
            self.finish(previous)?;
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
    /// At most one snapshot can be on the wire at a time.
    pub fn poll_snapshot(
        &mut self,
        refresh_due: bool,
    ) -> Option<Result<NotificationHostResponse, &'static str>> {
        if let Some(deadline) = self.snapshot_deadline {
            let result = match self.responses.as_ref().map(Receiver::try_recv) {
                Some(Ok(response)) => Ok(response),
                Some(Err(TryRecvError::Empty)) if Instant::now() < deadline => return None,
                Some(Err(TryRecvError::Empty)) => Err("notification-response-timeout"),
                Some(Err(TryRecvError::Disconnected)) | None => {
                    Err("notification-response-unavailable")
                }
            };
            return Some(self.finish(result));
        }
        if !refresh_due || !self.restart_allowed(Instant::now()) {
            return None;
        }
        if let Err(reason) = self.ensure_started() {
            return Some(Err(reason));
        }
        if let Err(reason) = self.send(&NotificationMutation::Snapshot) {
            return Some(self.finish(Err(reason)));
        }
        self.snapshot_deadline = Some(Instant::now() + SNAPSHOT_TIMEOUT);
        None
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
        self.snapshot_deadline = None;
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
        if self.compatibility_enabled {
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
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(response) = serde_json::from_str(&line) else {
                    break;
                };
                if sender.send(response).is_err() {
                    break;
                }
            }
        });
        self.child = Some(child);
        self.input = Some(input);
        self.responses = Some(receiver);
        self.connection_generation = self.connection_generation.saturating_add(1);
        Ok(())
    }

    fn reset(&mut self) {
        self.input.take();
        self.responses.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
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
        client.snapshot_deadline = Some(Instant::now() + SNAPSHOT_TIMEOUT);
        assert!(client.poll_snapshot(true).is_none());
        assert_eq!(
            client.request(&NotificationMutation::Health, Duration::ZERO),
            Err("notification-snapshot-pending")
        );
        assert!(client.snapshot_deadline.is_some());
        sender
            .send(NotificationHostResponse::Rejected("test-response".into()))
            .unwrap();
        assert_eq!(
            client.poll_snapshot(false),
            Some(Ok(NotificationHostResponse::Rejected(
                "test-response".into()
            )))
        );
        assert!(client.snapshot_deadline.is_none());
        client.snapshot_deadline = Some(Instant::now());
        assert_eq!(
            client.poll_snapshot(false),
            Some(Err("notification-response-timeout"))
        );
        assert!(client.responses.is_none());
    }

    #[test]
    fn a_full_restart_budget_cools_down_and_then_reopens() {
        let mut client = NotificationClient::adjacent(false).unwrap();
        let now = Instant::now();
        for _ in 0..MAX_CONSECUTIVE_RESTARTS {
            client.record_failure(now);
        }
        assert!(!client.restart_allowed(now));
        assert!(client.poll_snapshot(true).is_none());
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
