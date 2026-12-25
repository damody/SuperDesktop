//! GPUI taskbar surface, model, interaction, and truthful status boundary.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

mod advanced;
mod assets;
mod auto_hide;
mod disk_usage_view;
mod grouping;
mod interaction;
mod launcher_calculation;
mod layout;
mod notification_area;
mod notification_overflow;
mod process_memory_view;
mod show_desktop;
mod start;
mod start_search;
mod status;
mod surface;
mod system_control_context;
mod system_flyout;
mod system_performance;
mod task_view;
mod taskbar_settings;
mod tracker;
mod view;
mod windows_metrics;

pub use advanced::{
    AdvancedTaskbarPreferences, AltTabDismissAction, AltTabView, FlyoutAction, FlyoutHoverAction,
    FlyoutModel, HOVER_PREVIEW_CLOSE_GRACE_MS, HOVER_PREVIEW_DELAY_MS, HoverPreviewController,
    JumpListGroup, JumpListModel, JumpListView, PreviewCard, ProgressState, TaskFlyoutView,
    TaskBadge, TaskOverlay, TaskVisualState,
};
pub use assets::TaskbarAssets;
pub use auto_hide::{
    AUTO_HIDE_DELAY_MS, AUTO_HIDE_REVEAL_PIXELS, AutoHideEffect, AutoHideEndpoints, AutoHideInput,
    AutoHideState, PhysicalPoint, PhysicalRect, auto_hide_endpoints, auto_hide_endpoints_for_edge,
    reduce_auto_hide,
};
pub use disk_usage_view::OpenDiskRoot;
pub use grouping::{GroupModel, PinChange, TaskGroup};
pub use interaction::{
    AccessibleTask, FixedEntry, GroupSelection, RepairPrompt, TaskAction, TaskEffect,
    TaskInteraction, TaskSource,
};
pub use layout::{OverflowItem, SlotKind, TaskbarLayout, TaskbarRows, TaskbarSlot};
pub use notification_area::{
    NotificationAccessibleNode, NotificationAreaModel, NotificationPlacement,
};
pub use notification_overflow::{
    NotificationOverflowAction, NotificationOverflowDismiss, NotificationOverflowView,
};
pub use show_desktop::{
    ShowDesktopObservation, ShowDesktopPlan, ShowDesktopSession, ShowDesktopTarget,
};
pub use start::{
    StartAccessibilityNode, StartActions, StartAvailability, StartControl, StartEffect,
    StartFailure, StartIconBatch, StartModel, StartPage, StartPowerAction, StartRenderProbe, StartResizeLimits, StartSnapshot,
    StartSource, StartTaskbarPinActions, StartView,
};
pub use start_search::StartSearch;
pub use status::{
    CoreStatus, ProviderState, StatusRegion, SystemFlyoutKind, SystemStatusAction, TestClock,
};
pub use surface::{
    AppBarEffect, AppBarMode, AppBarRegistry, MonitorBar, MonitorGeometry, SurfaceChange,
};
pub use system_control_context::{
    SystemControlContextAction, SystemControlContextCommand, SystemControlContextDismiss,
    SystemControlContextKind, SystemControlContextView,
};
pub use system_flyout::{
    NotificationCenterAction, NotificationCenterActionHandler, OpenSystemSettings, SystemFlyoutAction,
    SystemFlyoutDismiss, SystemFlyoutPresentation, SystemFlyoutTheme, SystemFlyoutView,
};
pub use system_performance::SystemPerformanceView;
pub use task_view::{
    DesktopCard, TaskViewAccessibleNode, TaskViewEffect, TaskViewModel, TaskViewSurface,
    VirtualDesktopSnapshot,
};
pub use taskbar_settings::{
    TaskbarContextAction, TaskbarContextCommand, TaskbarContextEffect, TaskbarContextModel,
    TaskbarContextView, TaskbarSessionMode, TaskbarSettingId, TaskbarSettingRow, TaskbarSettingsAction,
    TaskbarSettingsEffect, TaskbarSettingsModel, TaskbarSettingsSection, TaskbarSettingsView,
    TaskbarSurfaceDismiss, live_desktop_catalog, reset_live_desktop_catalog, resolve_desktop_locale,
};
pub use tracker::{
    Eligibility, OwnedWindowEvent, TaskWindow, TrackerPush, WindowObservation, WindowTracker,
};
pub use view::{
    LauncherInvocation, NotificationOverflowCallback, SystemControlContextCallback,
    SystemFlyoutCallback, TaskHoverCallback, TaskPrimaryCallback, TaskbarBackgroundContextCallback,
    TaskGesture, TaskbarAreaCallback, TaskbarAreaGesture, TaskGestureCallback, TaskbarCallbacks, TaskbarReorderCallback, TaskbarResizeCallback, TaskbarView,
};
pub use windows_metrics::WindowsGuiMetrics;

pub const CRATE_ROLE: &str = "taskbar GPUI surface and window-management boundary";

pub fn desktop_appearance(
    appearance: gpui::WindowAppearance,
) -> platform_win::common::appearance::DesktopAppearance {
    platform_win::common::appearance::DesktopAppearance::current(matches!(
        appearance,
        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
    ))
}
