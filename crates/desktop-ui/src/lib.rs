//! GPUI desktop surface models and rendering boundary.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

mod context_menu;
mod geometry;
mod interaction;
mod layout;
mod namespace;
mod operations;
mod view;
mod wallpaper;
mod watcher;

pub use context_menu::{MenuAccessibleNode, MenuModel};
pub use geometry::{
    DesktopSurfaceRegistry, Dpi, LogicalPoint, LogicalRect, MonitorDescriptor, SurfaceChange,
    SurfaceState,
};
pub use interaction::{
    AccessibleAction, AccessibleNode, ActivationController, ActivationEffect, ActivationSource,
    AssociationRequest, RepairState, TerminalResult,
};
pub use layout::{
    DesktopLayout, DesktopSortKey, DesktopSortRecord, GridMetrics, PersistedPosition,
    SelectionGesture, SelectionModel, SortDirection, sort_desktop_records,
};
pub use namespace::{
    DesktopItem, DesktopOrigin, IconDescriptor, ItemCapabilities, merge_desktop_items,
};
pub use operations::{
    DeletePolicy, DesktopOperation, DesktopOperationController, DesktopOperationError,
    DesktopOperationRequest, DesktopOperationTerminal, OperationProgress, TransferIntent,
    execute_desktop_operation,
};
pub use view::{DesktopTransferStatus, DesktopView};
pub use wallpaper::{
    BoundedWallpaperCache, ImageSize, Placement, WallpaperError, WallpaperMode,
    load_wallpaper_for_viewport, wallpaper_placement,
};
pub use watcher::{DesktopWatcherQueue, WatcherDelta, WatcherKind, WatcherPush};

pub const CRATE_ROLE: &str = "desktop GPUI surface and interaction boundary";
