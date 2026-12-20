//! Linux integration boundary.
//!
//! Mirrors the public `common::<module>` surface of `platform-win` so the
//! shared crates compile unchanged; consumers import it as `platform_win`.
//! Empty on other targets so `cargo check --workspace` still covers Windows.
#![cfg(target_os = "linux")]

pub mod common;
mod gnome_windows;
mod icon_theme;
mod notifications;
mod sni;
mod util;
mod x11;

/// Marker naming the role of this crate.
pub const CRATE_ROLE: &str = "Linux platform boundary";
