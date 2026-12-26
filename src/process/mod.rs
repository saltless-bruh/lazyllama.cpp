//! PID-based process control (REQ-PROC-001…007, REQ-TUI-010; INV-09). Every action targets one
//! PID, is identity-checked against the snapshot the operator acted on, and is signalled through
//! a pidfd taken at selection time where the kernel supports it.
mod error;
mod identity;
mod runtime_tree;
mod signal;
mod table;
mod target;

pub use error::{Outcome, ProcessError};
pub use identity::{Identity, classify_pidfd_errno, identity, open_pidfd, tgid};
pub use runtime_tree::{own_descendants, runtime_tree, tree_of};
pub use signal::{
    describe_kill, describe_terminate, kill, kill_guarded, terminate, terminate_guarded,
};
pub use table::{
    GpuApp, NOT_A_GPU_PROCESS, ProcessInfo, gpu_rows, parse_compute_apps, ram_rows,
    snapshot_from_sysinfo, table,
};
pub use target::{Guard, Target, check};
