//! Linux counterpart of `platform-win::common::installer_processes`.
//!
//! The Windows installer must stop helper processes before replacing files.
//! On Linux running executables can be replaced in place, so there is nothing
//! to quiesce.

use std::path::Path;

pub fn quiesce_idle_superdesktop_helpers(directory: &Path) -> Result<usize, String> {
    let _ = directory;
    Ok(0)
}

pub fn installation_paths_equal(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}
