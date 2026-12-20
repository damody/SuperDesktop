//! Linux counterpart of `platform-win::common::windows_notification_events`.
//!
//! Desktop notifications are observed on the session bus: SuperDesktop's own
//! notification server when it owns `org.freedesktop.Notifications`, or a
//! passive bus monitor of `Notify`/`CloseNotification` calls when another
//! server (GNOME Shell) owns the name. Ids keep the `windows:<n>` shape the
//! shared host parses; `<n>` is the freedesktop notification id.

use std::collections::BTreeSet;
use std::sync::Arc;

use shell_provider_protocol::{
    OwnedNotification, WindowsNotificationAccess, WindowsNotificationEventStatus,
};

use crate::notifications::{NotificationFeed, NotificationMode};

const MAX_NATIVE_NOTIFICATIONS: usize = 400;
const MAX_WINDOWS_NOTIFICATIONS: usize = 100;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowsNotificationBatch {
    pub notifications: Vec<OwnedNotification>,
    pub status: WindowsNotificationEventStatus,
    pub skipped: usize,
}

pub fn parse_windows_notification_id(value: &str) -> Option<u32> {
    let raw = value.strip_prefix("windows:")?;
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn reduce_notifications(notifications: &mut Vec<OwnedNotification>) {
    notifications.sort_by(|left, right| {
        right
            .admitted_unix_ms
            .cmp(&left.admitted_unix_ms)
            .then_with(|| left.notification_id.cmp(&right.notification_id))
    });
    let mut seen = BTreeSet::new();
    notifications.retain(|notification| seen.insert(notification.notification_id.clone()));
    notifications.truncate(MAX_WINDOWS_NOTIFICATIONS);
}

pub struct WindowsNotificationEventSource {
    feed: Arc<NotificationFeed>,
}

impl WindowsNotificationEventSource {
    pub fn new() -> Result<Self, String> {
        Self::new_with_access_request(true)
    }

    /// There is no access prompt on Linux; the request flag is ignored.
    pub fn new_with_access_request(request_access: bool) -> Result<Self, String> {
        let _ = request_access;
        Ok(Self {
            feed: crate::notifications::shared_feed()?,
        })
    }

    pub fn access_status(&self) -> WindowsNotificationEventStatus {
        let (access, reason) = match self.feed.mode() {
            NotificationMode::Server | NotificationMode::Monitor => (WindowsNotificationAccess::Allowed, String::new()),
            NotificationMode::Unavailable(reason) => (WindowsNotificationAccess::Unavailable, reason),
        };
        WindowsNotificationEventStatus {
            access,
            synchronized: false,
            last_change: self.feed.last_change(),
            reason,
        }
    }

    pub fn take_dirty(&self) -> bool {
        self.feed.take_dirty()
    }

    pub fn last_native_id(&self) -> u32 {
        self.feed.last_id()
    }

    pub fn snapshot(&self) -> Result<WindowsNotificationBatch, String> {
        let mut status = self.access_status();
        if status.access != WindowsNotificationAccess::Allowed {
            return Ok(WindowsNotificationBatch {
                notifications: Vec::new(),
                status,
                skipped: 0,
            });
        }
        status.synchronized = true;
        let mut notifications: Vec<OwnedNotification> = self.feed.notifications();
        notifications.truncate(MAX_NATIVE_NOTIFICATIONS);
        reduce_notifications(&mut notifications);
        Ok(WindowsNotificationBatch {
            notifications,
            status,
            skipped: 0,
        })
    }

    pub fn remove(&self, native_id: u32) -> Result<(), String> {
        self.feed.remove(native_id)
    }

    pub fn clear(&self) -> Result<(), String> {
        self.feed.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_ids_parse() {
        assert_eq!(parse_windows_notification_id("windows:42"), Some(42));
        assert_eq!(parse_windows_notification_id("windows:"), None);
        assert_eq!(parse_windows_notification_id("linux:1"), None);
    }
}
