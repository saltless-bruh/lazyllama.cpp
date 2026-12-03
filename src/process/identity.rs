//! Process identity from `/proc` and pidfd opening.
use super::error::ProcessError;
use rustix::process::{Pid, PidfdFlags};
use std::os::fd::OwnedFd;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub start_time_ticks: u64,
    pub uid: u32,
}

/// `/proc/<pid>/stat` field 22 and `/proc/<pid>/status` `Uid:`. `None` when the PID is gone or a
/// zombie (a reaped-but-not-waited child counts as exited).
pub fn identity(pid: u32) -> Option<Identity> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = after.split_whitespace().collect(); // fields[0] is field 3 (state)
    if fields.first() == Some(&"Z") {
        return None;
    }
    let start_time_ticks = fields.get(19)?.parse().ok()?; // field 22
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(Identity {
        start_time_ticks,
        uid,
    })
}

/// `Tgid:` from `/proc/<pid>/status`: the thread-group leader (the process) `pid` belongs to.
/// `Tgid != pid` means `pid` is a thread (TID), never a process.
pub fn tgid(pid: u32) -> Option<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("Tgid:"))?
        .trim()
        .parse()
        .ok()
}

/// Map a `pidfd_open(2)` failure (RF-4): only `ENOSYS` (kernel without pidfd) falls back to
/// `kill(2)`; `ESRCH` means the process is gone (`Changed`); anything else (`EMFILE`, `EPERM`, …)
/// is surfaced rather than silently reopening the PID-recycle window.
pub fn classify_pidfd_errno(e: rustix::io::Errno) -> Result<Option<OwnedFd>, ProcessError> {
    use rustix::io::Errno;
    match e {
        Errno::NOSYS => Ok(None),
        Errno::SRCH => Err(ProcessError::Changed(
            "the process no longer exists (pidfd_open: ESRCH)".into(),
        )),
        other => Err(ProcessError::Signal(format!(
            "pidfd_open failed: {}",
            std::io::Error::from(other)
        ))),
    }
}

/// Open a pidfd for `pid`; `Ok(None)` only where the kernel has no pidfd support.
pub fn open_pidfd(pid: u32) -> Result<Option<OwnedFd>, ProcessError> {
    let Some(p) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return Err(ProcessError::Changed(format!("{pid} is not a valid PID")));
    };
    match rustix::process::pidfd_open(p, PidfdFlags::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(e) => classify_pidfd_errno(e),
    }
}
