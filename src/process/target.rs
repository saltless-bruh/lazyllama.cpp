//! The selected process (`Target`), who may be signalled (`Guard`), and the pre-signal `check`.
use super::error::ProcessError;
use super::identity::{Identity, identity, open_pidfd, tgid};
use super::table::ProcessInfo;
use std::collections::BTreeMap;
use std::os::fd::OwnedFd;

/// What the operator selected: PID + identity snapshot + a pidfd when the kernel gives one.
#[derive(Debug)]
pub struct Target {
    pub pid: u32,
    pub name: String,
    pub identity: Identity,
    pub(super) pidfd: Option<OwnedFd>,
    /// A `pidfd_open` failure other than ENOSYS, reported by [`check`] before anything is signalled.
    pub(super) open_error: Option<ProcessError>,
}

impl Target {
    pub fn select(info: &ProcessInfo) -> Self {
        let (pidfd, open_error) = match open_pidfd(info.pid) {
            Ok(fd) => (fd, None),
            Err(e) => (None, Some(e)),
        };
        Self {
            pid: info.pid,
            name: info.name.clone(),
            identity: Identity {
                start_time_ticks: info.start_time_ticks,
                uid: info.uid,
            },
            pidfd,
            open_error,
        }
    }
    /// The `kill(2)` fallback path (kernels without pidfd), also used by tests.
    pub fn without_pidfd(info: &ProcessInfo) -> Self {
        Self {
            pid: info.pid,
            name: info.name.clone(),
            identity: Identity {
                start_time_ticks: info.start_time_ticks,
                uid: info.uid,
            },
            pidfd: None,
            open_error: None,
        }
    }
    /// Snapshot `pid` now: identity from `/proc` plus a pidfd (REQ-PROC-004). `Changed` when the
    /// PID does not exist, is a zombie, or cannot be read.
    pub fn snapshot(pid: u32) -> Result<Self, ProcessError> {
        let identity = identity(pid)
            .ok_or_else(|| ProcessError::Changed(format!("PID {pid} does not exist")))?;
        if let Some(leader) = tgid(pid).filter(|l| *l != pid) {
            return Err(ProcessError::Protected(format!(
                "PID {pid} is a thread of PID {leader}; only whole processes can be signalled"
            )));
        }
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|c| c.trim().to_string())
            .unwrap_or_default();
        let info = ProcessInfo {
            pid,
            name,
            memory_bytes: 0,
            gpu_memory_bytes: None,
            gpu_memory_reason: None,
            command: None,
            start_time_ticks: identity.start_time_ticks,
            uid: identity.uid,
        };
        Ok(Self::select(&info))
    }
    pub fn has_pidfd(&self) -> bool {
        self.pidfd.is_some()
    }
}

/// Who may be signalled (REQ-PROC-005). `own_uids` = {euid, ruid, SUDO_UID} (design P1-D8).
#[derive(Debug, Clone)]
pub struct Guard {
    pub own_uids: Vec<u32>,
    pub self_pid: u32,
    pub runtime_pids: Vec<u32>,
    /// The processes of the helper trees, each with the id of its helper.
    pub helper_pids: BTreeMap<u32, String>,
}
impl Guard {
    pub fn current(runtime_pids: Vec<u32>) -> Self {
        let mut own_uids = vec![
            rustix::process::geteuid().as_raw(),
            rustix::process::getuid().as_raw(),
        ];
        if let Some(s) = std::env::var("SUDO_UID").ok().and_then(|v| v.parse().ok()) {
            own_uids.push(s);
        }
        own_uids.sort_unstable();
        own_uids.dedup();
        Self {
            own_uids,
            self_pid: std::process::id(),
            runtime_pids,
            helper_pids: BTreeMap::new(),
        }
    }
}

/// Structural protection, then identity, then ownership. Nothing is signalled on `Err`.
pub fn check(t: &Target, g: &Guard) -> Result<(), ProcessError> {
    // A TID signals its whole thread group, so judge the leader the TID belongs to (REQ-PROC-005).
    let leader = tgid(t.pid).unwrap_or(t.pid);
    if leader == 1 {
        return Err(ProcessError::Protected("PID 1 is never a target".into()));
    }
    if leader == g.self_pid {
        return Err(ProcessError::Protected(
            "lazyllama will not signal itself".into(),
        ));
    }
    if let Some(id) = g.helper_pids.get(&leader) {
        return Err(ProcessError::Protected(format!(
            "PID {} belongs to helper {id:?}; Ctrl+K and `service stop` do not stop it, restart the daemon to restart it",
            t.pid
        )));
    }
    if g.runtime_pids.contains(&leader) {
        return Err(ProcessError::Protected(format!(
            "PID {} belongs to the runtime's process tree; stop the runtime through its lifecycle (Ctrl+K)",
            t.pid
        )));
    }
    if leader != t.pid {
        return Err(ProcessError::Protected(format!(
            "PID {} is a thread of PID {leader}; only whole processes can be signalled",
            t.pid
        )));
    }
    if let Some(e) = &t.open_error {
        return Err(e.clone());
    }
    match identity(t.pid) {
        Some(now) if now == t.identity => {}
        Some(now) => {
            return Err(ProcessError::Changed(format!(
                "PID {} changed since selection (start {} → {}, uid {} → {})",
                t.pid, t.identity.start_time_ticks, now.start_time_ticks, t.identity.uid, now.uid
            )));
        }
        None => {
            return Err(ProcessError::Changed(format!(
                "PID {} no longer exists",
                t.pid
            )));
        }
    }
    if !g.own_uids.contains(&t.identity.uid) {
        return Err(ProcessError::Protected(format!(
            "PID {} is owned by uid {}, not the operator",
            t.pid, t.identity.uid
        )));
    }
    Ok(())
}
