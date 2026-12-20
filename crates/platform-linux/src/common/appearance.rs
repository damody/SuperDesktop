//! Linux counterpart of `platform-win::common::appearance`: effective
//! SuperDesktop appearance on the GPUI thread.

use std::{
    cell::Cell,
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::{
        Once,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use settings_store::ThemePreference;

use crate::util;

thread_local! {
    static PREFERENCES: Cell<(ThemePreference, bool)> = const { Cell::new((ThemePreference::System, false)) };
    static SYSTEM_CONTRAST: Cell<Option<bool>> = const { Cell::new(None) };
    static SYSTEM_APPEARANCE_CHANGED: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesktopAppearance {
    Light,
    Dark,
    HighContrast,
}

impl DesktopAppearance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::HighContrast => "high-contrast",
        }
    }

    pub fn current(system_dark: bool) -> Self {
        if let Some(override_theme) = std::env::var("SUPERDESKTOP_THEME")
            .ok()
            .as_deref()
            .and_then(Self::explicit_override)
        {
            return override_theme;
        }
        let (theme, prefer_contrast) = PREFERENCES.get();
        let system_contrast = SYSTEM_CONTRAST.with(|cached| {
            if let Some(enabled) = cached.get() {
                return enabled;
            }
            let enabled = read_system_high_contrast();
            cached.set(Some(enabled));
            enabled
        });
        Self::from_preferences(theme, prefer_contrast || system_contrast, system_dark)
    }

    fn explicit_override(theme: &str) -> Option<Self> {
        match theme {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            "high-contrast" => Some(Self::HighContrast),
            _ => None,
        }
    }

    const fn from_preferences(theme: ThemePreference, contrast: bool, system_dark: bool) -> Self {
        if contrast {
            return Self::HighContrast;
        }
        match theme {
            ThemePreference::Light => Self::Light,
            ThemePreference::Dark => Self::Dark,
            ThemePreference::System if system_dark => Self::Dark,
            ThemePreference::System => Self::Light,
        }
    }
}

pub fn set_desktop_appearance_preferences(theme: ThemePreference, high_contrast: bool) -> bool {
    let preferences = (theme, high_contrast);
    let changed = PREFERENCES.replace(preferences) != preferences;
    if changed {
        SYSTEM_APPEARANCE_CHANGED.set(true);
    }
    changed
}

pub(crate) fn invalidate_system_appearance() -> bool {
    let _ = SYSTEM_CONTRAST.try_with(|cached| cached.set(None));
    SYSTEM_APPEARANCE_CHANGED
        .try_with(|changed| !changed.replace(true))
        .unwrap_or(false)
}

static CONTRAST_SIGNAL: AtomicBool = AtomicBool::new(false);
static CONTRAST_MONITOR: Once = Once::new();

/// Stands in for `WM_SETTINGCHANGE(SPI_SETHIGHCONTRAST)`: a `gsettings
/// monitor` child reports each change of the GNOME high-contrast switch, and
/// the task inventory turns that into an appearance invalidation on the GPUI
/// thread.
pub(crate) fn poll_system_appearance_signal() -> bool {
    CONTRAST_MONITOR.call_once(|| {
        let Ok(mut child) = Command::new("gsettings")
            .args(["monitor", "org.gnome.desktop.a11y.interface", "high-contrast"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("superdesktop-contrast-monitor".into())
            .spawn(move || {
                for _ in BufReader::new(stdout).lines().map_while(Result::ok) {
                    CONTRAST_SIGNAL.store(true, Ordering::Release);
                }
                let _ = child.wait();
            });
    });
    CONTRAST_SIGNAL.swap(false, Ordering::AcqRel) && invalidate_system_appearance()
}

pub fn take_system_appearance_change() -> bool {
    SYSTEM_APPEARANCE_CHANGED.replace(false)
}

/// GNOME's accessibility "High Contrast" switch.
fn read_system_high_contrast() -> bool {
    util::output_with_timeout(
        "gsettings",
        ["get", "org.gnome.desktop.a11y.interface", "high-contrast"],
        Duration::from_millis(500),
    )
    .is_some_and(|value| value.trim() == "true")
}

#[cfg(test)]
mod tests {
    use super::{DesktopAppearance as Appearance, ThemePreference as Preference};

    #[test]
    fn appearance_resolves_system_mode_preferences_and_contrast() {
        assert_eq!(
            Appearance::from_preferences(Preference::System, false, true),
            Appearance::Dark
        );
        assert_eq!(
            Appearance::from_preferences(Preference::System, false, false),
            Appearance::Light
        );
        assert_eq!(
            Appearance::from_preferences(Preference::Light, false, true),
            Appearance::Light
        );
        assert_eq!(
            Appearance::from_preferences(Preference::Dark, false, false),
            Appearance::Dark
        );
        assert_eq!(
            Appearance::from_preferences(Preference::Dark, true, false),
            Appearance::HighContrast
        );
        assert_eq!(
            Appearance::explicit_override("light"),
            Some(Appearance::Light)
        );
        assert_eq!(Appearance::explicit_override("unknown"), None);
    }
}
