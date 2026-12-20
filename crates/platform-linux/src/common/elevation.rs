//! Linux counterpart of `platform-win::common::elevation`.
//!
//! SuperDesktop never replaces the Linux session shell, so there is no
//! elevated helper to run. The function exists for API parity only.

use std::{path::Path, time::Duration};

pub fn run_elevated_helper(
    executable: &Path,
    arguments: &str,
    timeout: Duration,
) -> Result<u32, &'static str> {
    let _ = (executable, arguments, timeout);
    Err("elevation-unsupported-on-linux")
}
