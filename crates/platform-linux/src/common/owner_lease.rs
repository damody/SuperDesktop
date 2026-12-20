//! Linux counterpart of `platform-win::common::owner_lease`.
//!
//! One SuperDesktop owner per user session: an exclusive `flock` on
//! `$XDG_RUNTIME_DIR/superdesktop/owner.lock`, released when the process exits.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;

use super::guardian_lease::{FileIdentity, canonical_file_identity};
use crate::util;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessOwnerIdentity {
    pub pid: u32,
    pub creation_time: u64,
    pub session_id: u32,
    pub user_sid_hex: String,
    pub authentication_id: u64,
    pub executable: String,
    pub file: FileIdentity,
}

pub struct SessionOwnerMutex {
    lock: Option<File>,
    identity: ProcessOwnerIdentity,
}

impl SessionOwnerMutex {
    pub fn acquire() -> Result<Self, &'static str> {
        let directory = util::runtime_dir().join("superdesktop");
        Self::acquire_at(&directory.join("owner.lock"))
    }

    fn acquire_at(path: &std::path::Path) -> Result<Self, &'static str> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "owner-lock-directory")?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|_| "owner-lock-open")?;
        // SAFETY: the descriptor belongs to `file`, which outlives the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("owner-already-running");
        }
        let identity = current_identity()?;
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", identity.pid);
        Ok(Self {
            lock: Some(file),
            identity,
        })
    }

    pub fn identity(&self) -> &ProcessOwnerIdentity {
        &self.identity
    }

    pub fn revalidate(&self) -> Result<(), &'static str> {
        if self.lock.is_none() || current_identity()? != self.identity {
            Err("owner-identity-drift")
        } else {
            Ok(())
        }
    }

    pub fn release(mut self) -> Result<(), &'static str> {
        // Closing the descriptor releases the flock.
        self.lock.take().map(drop).ok_or("owner-already-released")
    }
}

fn current_identity() -> Result<ProcessOwnerIdentity, &'static str> {
    let executable = std::env::current_exe().map_err(|_| "owner-executable")?;
    let (executable, file) = canonical_file_identity(&executable.to_string_lossy())?;
    let stat = std::fs::read_to_string("/proc/self/stat").map_err(|_| "owner-process-stat")?;
    Ok(ProcessOwnerIdentity {
        pid: std::process::id(),
        creation_time: process_start_ticks(&stat).ok_or("owner-process-start")?,
        // SAFETY: getsid/getuid have no preconditions.
        session_id: unsafe { libc::getsid(0) } as u32,
        user_sid_hex: format!("{:x}", unsafe { libc::getuid() }),
        authentication_id: 0,
        executable,
        file,
    })
}

/// Field 22 of `/proc/<pid>/stat` (start time in clock ticks). The command
/// name in field 2 may contain spaces, so parse after the last `)`.
pub(crate) fn process_start_ticks(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_owner_is_rejected_until_release() {
        let directory = std::env::temp_dir().join(format!("sd-owner-{}", std::process::id()));
        let path = directory.join("owner.lock");
        let first = SessionOwnerMutex::acquire_at(&path).unwrap();
        first.revalidate().unwrap();
        assert!(matches!(
            SessionOwnerMutex::acquire_at(&path),
            Err("owner-already-running")
        ));
        first.release().unwrap();
        let second = SessionOwnerMutex::acquire_at(&path).unwrap();
        drop(second);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn start_ticks_parse_after_command_name_with_spaces() {
        let stat = "123 (a b) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 4242 rest";
        assert_eq!(process_start_ticks(stat), Some(4242));
    }
}
