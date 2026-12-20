//! Linux counterpart of `platform-win::common::explorer_recovery`.
//!
//! There is no Explorer shell to stop or restore on Linux; SuperDesktop runs
//! next to the desktop environment's own shell.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellRecoveryOutcome {
    ShownExisting { process_id: u32 },
    SpawnedVerified { process_id: u32 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellShutdownOutcome {
    AlreadyAbsent,
    ClosedGracefully { process_id: u32 },
    Terminated { process_id: u32 },
}

/// There is no Explorer recovery target on Linux.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedExplorer;

impl TrustedExplorer {
    pub fn resolve() -> Result<Self, &'static str> {
        Err("explorer-shell-not-applicable-on-linux")
    }
}

pub fn shutdown_trusted_explorer_shell() -> Result<ShellShutdownOutcome, &'static str> {
    Ok(ShellShutdownOutcome::AlreadyAbsent)
}

pub fn trusted_explorer_shell_present() -> Result<bool, &'static str> {
    Ok(false)
}

pub fn recover_explorer_shell() -> Result<ShellRecoveryOutcome, &'static str> {
    Err("explorer-shell-not-applicable-on-linux")
}
