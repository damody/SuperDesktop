//! Versioned, platform-neutral settings schema and persistence boundary.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

mod json;
mod schema;
mod store;

pub use explorer_i18n::AppLocale;
pub use schema::{
    AccessibilitySettings, DecodeOutcome, DesktopPosition, DesktopSettings, DesktopSortDirection,
    DesktopSortKey, ExecutionPreference, RuntimeMode, SettingsCorrection, SettingsError,
    EmptyAreaAction, SettingsV1, StartSettings, TaskGroupClick, TaskMiddleClick, TaskRightClick,
    TaskbarAlignment, TaskbarEdge, TaskbarSearchMode, TaskbarSettings, TaskbarTweaks, TaskbarWheel,
    ThemePreference, WallpaperMode, WallpaperSettings,
};
pub use store::{
    AtomicSettingsFileSystem, FixtureRootGuard, LoadOutcome, SettingsStore, StoreError,
};

pub const CRATE_ROLE: &str = "settings persistence boundary";
