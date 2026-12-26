//! The process tree of one helper: is the listener on its port one of its own, and is the tree
//! surely gone before anything takes its place (REQ-RT-023/AC3, AC5).
use super::backend::{Backend, Running, StopError};
use super::health;
use crate::config;
use crate::process::tree_of;
use std::sync::Arc;
use std::time::Duration;

/// Runs, not a zombie.
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| {
        s.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with(['Z', 'X']))
    })
}

/// `Ok` only when every process that listens where the health probe connects is a live process
/// of this helper's tree. Another local process on the port must not get the helper's key.
pub(super) async fn owns_port(running: &Running) -> Result<(), String> {
    let port = running.port();
    let holders = health::loopback_holders(port).await;
    if holders.is_empty() {
        return Err(format!(
            "the process that listens on port {port} cannot be determined"
        ));
    }
    let tree = tree_of(running.pid());
    match holders.iter().find(|p| !tree.contains(p) || !alive(**p)) {
        Some(pid) => Err(format!(
            "port {port} is served by pid {pid}, which is not this helper's"
        )),
        None => Ok(()),
    }
}

/// Stop the tree and return only when it is gone. A guard that does not obey in time is killed
/// with everything under it, by exact PID (INV-09). `stuck` is told when even that leaves a
/// process; this still waits for it, so that no second one is started beside it.
pub(super) async fn end(
    backend: &Arc<dyn Backend>,
    running: &Running,
    log: impl Fn(String),
    stuck: impl FnOnce(),
) {
    let Err(late) = backend.stop(running).await else {
        return;
    };
    log(format!("{late}; its process tree is killed"));
    let StopError::Timeout { budget, .. } = late;
    // listed while the guard lives: it adopts what is orphaned under it
    let tree = tree_of(running.pid());
    for pid in tree.iter().rev() {
        if let Some(p) = rustix::process::Pid::from_raw(*pid as i32) {
            // ignored: it ended in the meantime; what is left is waited for below
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
    }
    let gone = async {
        running.wait_exit().await;
        while tree.iter().any(|p| alive(*p)) {
            tokio::time::sleep(Duration::from_millis(config::SCRATCH_HEALTH_POLL_MS)).await;
        }
    };
    tokio::pin!(gone);
    if tokio::time::timeout(budget, &mut gone).await.is_err() {
        log(format!(
            "the process tree of pid {} did not end after SIGKILL",
            running.pid()
        ));
        stuck();
        gone.await;
    }
}
