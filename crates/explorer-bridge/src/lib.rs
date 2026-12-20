//! Safe external-process bridge for the separately built SuperExplorer product.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("SuperDesktop is supported only on Windows and Linux targets.");

mod admission;
mod command;
mod indexed_search;
mod launcher;
mod repair;
mod resolver;

pub use admission::{AdmissionDiagnostic, AdmissionDispatcher, AdmissionTerminal, MonotonicMillis};
pub use command::{
    LaunchSpec, build_default_launch, build_folder_launch, build_reveal_launch, build_win_e_launch,
};
pub use indexed_search::{query_indexed_paths, query_launcher_indexed_paths};
pub use launcher::{LaunchOutcome, ProcessLauncher, invoke_completion_callback};
pub use repair::{RepairAction, RepairModel, redacted_diagnostic, repair_model};
pub use resolver::{ExecutableCandidate, ExecutableResolver, ResolvedExecutable, ResolverTrace};

pub const CRATE_ROLE: &str = "safe external SuperExplorer process bridge";
