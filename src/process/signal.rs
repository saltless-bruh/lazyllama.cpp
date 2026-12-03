//! Signalling an exact PID (SIGTERM with grace, SIGKILL) and the operator-facing log lines.
use super::error::{Outcome, ProcessError};
use super::identity::identity;
use super::target::{Guard, Target, check};
use rustix::process::{Pid, Signal};
use std::time::{Duration, Instant};

fn send(t: &Target, sig: Signal) -> std::io::Result<()> {
    match &t.pidfd {
        Some(fd) => rustix::process::pidfd_send_signal(fd, sig).map_err(std::io::Error::from),
        None => {
            let pid = Pid::from_raw(i32::try_from(t.pid).unwrap_or(0))
                .ok_or_else(|| std::io::Error::other("invalid pid"))?;
            rustix::process::kill_process(pid, sig).map_err(std::io::Error::from)
        }
    }
}

/// SIGTERM the exact PID, wait up to `grace`, report (REQ-PROC-003/AC1). Blocking: call from
/// `spawn_blocking`.
pub fn terminate_guarded(t: &Target, g: &Guard, grace: Duration) -> Result<Outcome, ProcessError> {
    check(t, g)?;
    if let Err(e) = send(t, Signal::TERM) {
        return Err(ProcessError::Signal(format!(
            "SIGTERM to {} failed: {e}",
            t.pid
        )));
    }
    let deadline = Instant::now() + grace;
    loop {
        if identity(t.pid) != Some(t.identity) {
            return Ok(Outcome::Exited);
        }
        if Instant::now() >= deadline {
            return Ok(Outcome::StillRunning);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// SIGKILL, only after a separate confirmation (REQ-PROC-003/AC2).
pub fn kill_guarded(t: &Target, g: &Guard) -> Result<(), ProcessError> {
    check(t, g)?;
    send(t, Signal::KILL)
        .map_err(|e| ProcessError::Signal(format!("SIGKILL to {} failed: {e}", t.pid)))
}

/// [`terminate_guarded`] with only the structural guard (no runtime tree).
pub fn terminate(t: &Target, grace: Duration) -> Result<Outcome, ProcessError> {
    terminate_guarded(t, &Guard::current(vec![]), grace)
}

/// [`kill_guarded`] with only the structural guard (no runtime tree).
pub fn kill(t: &Target) -> Result<(), ProcessError> {
    kill_guarded(t, &Guard::current(vec![]))
}

/// Operator-facing log line for a finished SIGTERM request (`grace_ms` is what was waited).
pub fn describe_terminate(
    t: &Target,
    result: &Result<Outcome, ProcessError>,
    grace_ms: u64,
) -> String {
    match result {
        Ok(Outcome::Exited) => format!(">>> PROCESS: SIGTERM {} ({}) → exited", t.pid, t.name),
        Ok(Outcome::StillRunning) => format!(
            ">>> PROCESS: SIGTERM {} ({}) → still_running after {grace_ms} ms; press X to SIGKILL",
            t.pid, t.name
        ),
        Err(e) => describe_refusal(e),
    }
}

/// Operator-facing log line for a finished SIGKILL request.
pub fn describe_kill(t: &Target, result: &Result<(), ProcessError>) -> String {
    match result {
        Ok(()) => format!(">>> PROCESS: SIGKILL {} ({}) sent", t.pid, t.name),
        Err(e) => describe_refusal(e),
    }
}

fn describe_refusal(e: &ProcessError) -> String {
    format!(">>> PROCESS: refused {}: {}", e.code().as_str(), e.reason())
}
