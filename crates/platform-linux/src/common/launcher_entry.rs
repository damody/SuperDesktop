//! `com.canonical.Unity.LauncherEntry` (Linux only, no Windows counterpart).
//!
//! Applications (Firefox, Chrome, Nautilus, download managers, …) broadcast
//! progress, badge counts and urgency for their desktop entry with the
//! `Update(app_uri, properties)` signal. This is the Linux analogue of
//! `ITaskbarList3::SetProgressValue` / `FlashWindowEx`.

use std::collections::{BTreeMap, HashMap};

use zbus::zvariant::OwnedValue;

#[derive(Clone, Debug, PartialEq)]
pub struct LauncherEntryState {
    /// Desktop file id, e.g. `firefox.desktop`.
    pub desktop_id: String,
    /// 0.0–1.0 when `progress-visible` is set.
    pub progress: Option<f64>,
    pub count: Option<i64>,
    pub urgent: bool,
}

impl LauncherEntryState {
    fn new(desktop_id: String) -> Self {
        Self { desktop_id, progress: None, count: None, urgent: false }
    }

    /// Applies one `Update` property map; absent keys keep their value.
    pub fn apply(&mut self, properties: &HashMap<String, OwnedValue>, visible: &mut (bool, bool)) {
        let get_bool = |key: &str| properties.get(key).and_then(|value| bool::try_from(value).ok());
        let get_f64 = |key: &str| properties.get(key).and_then(|value| f64::try_from(value).ok());
        let get_i64 = |key: &str| properties.get(key).and_then(|value| i64::try_from(value).ok());
        if let Some(progress_visible) = get_bool("progress-visible") {
            visible.0 = progress_visible;
        }
        if let Some(count_visible) = get_bool("count-visible") {
            visible.1 = count_visible;
        }
        if let Some(progress) = get_f64("progress") {
            self.progress = Some(progress.clamp(0.0, 1.0));
        }
        if let Some(count) = get_i64("count") {
            self.count = Some(count);
        }
        if let Some(urgent) = get_bool("urgent") {
            self.urgent = urgent;
        }
        if !visible.0 {
            self.progress = None;
        }
        if !visible.1 {
            self.count = None;
        }
    }
}

/// `application://firefox.desktop` → `firefox.desktop`.
pub fn desktop_id_from_uri(uri: &str) -> Option<String> {
    let id = uri.strip_prefix("application://").unwrap_or(uri).trim();
    (!id.is_empty() && !id.contains('/')).then(|| id.to_owned())
}

/// Listens on the session bus until the connection fails, calling
/// `on_change` with every entry's state after each update.
pub fn listen(mut on_change: impl FnMut(&[LauncherEntryState])) -> Result<(), String> {
    let connection = zbus::blocking::Connection::session().map_err(|error| format!("session bus: {error}"))?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("com.canonical.Unity.LauncherEntry")
        .and_then(|builder| builder.member("Update"))
        .map_err(|error| format!("match rule: {error}"))?
        .build();
    let messages = zbus::blocking::MessageIterator::for_match_rule(rule, &connection, Some(256))
        .map_err(|error| format!("subscribe: {error}"))?;
    let mut entries = BTreeMap::<String, (LauncherEntryState, (bool, bool))>::new();
    for message in messages {
        let Ok(message) = message else {
            continue;
        };
        let Ok((uri, properties)) = message.body().deserialize::<(String, HashMap<String, OwnedValue>)>() else {
            continue;
        };
        let Some(desktop_id) = desktop_id_from_uri(&uri) else {
            continue;
        };
        let (state, visible) = entries
            .entry(desktop_id.clone())
            .or_insert_with(|| (LauncherEntryState::new(desktop_id), (false, false)));
        state.apply(&properties, visible);
        if entries.len() > 256 {
            entries.retain(|_, (state, _)| state.progress.is_some() || state.urgent || state.count.is_some());
        }
        let snapshot = entries.values().map(|(state, _)| state.clone()).collect::<Vec<_>>();
        on_change(&snapshot);
    }
    Err("session bus closed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn value(value: Value<'_>) -> OwnedValue {
        value.try_to_owned().unwrap()
    }

    #[test]
    fn updates_apply_visibility_rules() {
        let mut state = LauncherEntryState::new("firefox.desktop".into());
        let mut visible = (false, false);
        let mut properties = HashMap::new();
        properties.insert("progress".to_owned(), value(Value::F64(0.4)));
        properties.insert("progress-visible".to_owned(), value(Value::Bool(true)));
        properties.insert("urgent".to_owned(), value(Value::Bool(true)));
        state.apply(&properties, &mut visible);
        assert_eq!(state.progress, Some(0.4));
        assert!(state.urgent);
        let mut hide = HashMap::new();
        hide.insert("progress-visible".to_owned(), value(Value::Bool(false)));
        state.apply(&hide, &mut visible);
        assert_eq!(state.progress, None);
        assert!(state.urgent);
    }

    #[test]
    fn uris_map_to_desktop_ids() {
        assert_eq!(desktop_id_from_uri("application://firefox.desktop").as_deref(), Some("firefox.desktop"));
        assert_eq!(desktop_id_from_uri("application://"), None);
        assert_eq!(desktop_id_from_uri("application://a/b.desktop"), None);
    }
}
