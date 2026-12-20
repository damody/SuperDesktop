//! Linux counterpart of `platform-win::common::guardian_lease`.
//!
//! The restricted guardian only protects a replaced Windows shell, which
//! SuperDesktop never does on Linux. Only file identity is shared.

use std::os::unix::fs::MetadataExt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub file_index: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandleCounts {
    pub before: u32,
    pub after: u32,
}

/// Canonical path plus (device, inode) identity of an existing file.
pub fn canonical_file_identity(path: &str) -> Result<(String, FileIdentity), &'static str> {
    let canonical = std::fs::canonicalize(path).map_err(|_| "file-identity-canonicalize")?;
    let metadata = canonical.metadata().map_err(|_| "file-identity-metadata")?;
    if !metadata.is_file() {
        return Err("file-identity-not-file");
    }
    Ok((
        canonical.to_string_lossy().into_owned(),
        FileIdentity {
            volume_serial: metadata.dev() as u32,
            file_index: metadata.ino(),
        },
    ))
}

pub fn equivalent_executable_identity(left: &str, right: &str) -> Result<bool, &'static str> {
    let (left_path, left_file) = canonical_file_identity(left)?;
    let (right_path, right_file) = canonical_file_identity(right)?;
    Ok(left_path == right_path && left_file == right_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_file_through_different_spellings_is_equivalent() {
        assert!(equivalent_executable_identity("/bin/sh", "/bin/../bin/sh").unwrap());
        assert!(canonical_file_identity("/definitely/missing").is_err());
    }
}

/// Rejection reasons of the (Windows-only) restricted lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseReject {
    Unsupported,
}

/// The guardian lease protects a replaced Windows shell; Linux never arms it.
pub fn child_accept_and_wait_expected_deferred_terminal(
    parent_raw: isize,
    channel_raw: isize,
    terminal_path: &str,
    deadline_ms: u32,
    expected_parent_executable: &str,
) -> Result<HandleCounts, LeaseReject> {
    let _ = (parent_raw, channel_raw, terminal_path, deadline_ms, expected_parent_executable);
    Err(LeaseReject::Unsupported)
}
