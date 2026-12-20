//! Linux counterpart of `platform-win::common::power`.
//!
//! Prefers the GNOME session manager (which shows its own confirmation and
//! lets applications inhibit), then logind via `systemctl`/`loginctl`.

use std::time::Duration;

use crate::util;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionPowerAction {
    SignOut,
    Restart,
    ShutDown,
}

pub fn confirm_and_execute(action: SessionPowerAction) -> Result<bool, String> {
    let question = match action {
        SessionPowerAction::SignOut => "Sign out now?",
        SessionPowerAction::Restart => "Restart the computer now?",
        SessionPowerAction::ShutDown => "Shut down the computer now?",
    };
    if !util::confirm("SuperDesktop power action", question) {
        return Ok(false);
    }
    for (program, arguments) in commands(action) {
        if util::which(program).is_some()
            && util::succeeds(program, arguments, Duration::from_secs(10))
        {
            return Ok(true);
        }
    }
    Err(format!("no session power command accepted {action:?}"))
}

fn commands(action: SessionPowerAction) -> Vec<(&'static str, Vec<&'static str>)> {
    let gnome = |method: &'static str, argument: &'static str| {
        (
            "gdbus",
            vec![
                "call",
                "--session",
                "--dest",
                "org.gnome.SessionManager",
                "--object-path",
                "/org/gnome/SessionManager",
                "--method",
                method,
                argument,
            ],
        )
    };
    match action {
        // Logout mode 1 = no confirmation dialog (we already asked).
        SessionPowerAction::SignOut => vec![
            gnome("org.gnome.SessionManager.Logout", "1"),
            ("loginctl", vec!["terminate-session", "self"]),
        ],
        SessionPowerAction::Restart => vec![
            gnome("org.gnome.SessionManager.Reboot", ""),
            ("systemctl", vec!["reboot"]),
        ],
        SessionPowerAction::ShutDown => vec![
            gnome("org.gnome.SessionManager.Shutdown", ""),
            ("systemctl", vec!["poweroff"]),
        ],
    }
    .into_iter()
    .map(|(program, arguments)| {
        (program, arguments.into_iter().filter(|argument| !argument.is_empty()).collect())
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_session_manager_and_a_logind_fallback() {
        for action in [
            SessionPowerAction::SignOut,
            SessionPowerAction::Restart,
            SessionPowerAction::ShutDown,
        ] {
            let commands = commands(action);
            assert_eq!(commands[0].0, "gdbus");
            assert!(commands[1].0 == "systemctl" || commands[1].0 == "loginctl");
            assert!(commands[0].1.iter().all(|argument| !argument.is_empty()));
        }
    }
}
