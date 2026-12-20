//! Windows integration boundary. No Shell capability is active in this crate yet.

/// Shared Windows capability adapters used by controlled composition spikes.
#[cfg(windows)]
pub mod common;

/// On Linux the same module paths are served by `platform-linux`, so shared
/// crates keep calling `platform_win::common::…` on both targets.
#[cfg(target_os = "linux")]
pub use platform_linux::common;

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

/// Marker proving this crate is a workspace foundation only.
pub const CRATE_ROLE: &str = "Windows platform boundary";
