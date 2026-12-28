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

/// Who answers on the port of a runtime.
pub(super) enum PortOwner {
    /// Every listener where the health probe connects is a live process of this tree.
    Ours,
    /// Another process listens there: it must not get the key (INV-06).
    Foreign(String),
    /// It cannot be told now; the answer is not taken as the runtime's own.
    Unknown(String),
}

/// `whose` names the tree in the message.
pub(super) async fn port_owner(running: &Running, whose: &str) -> PortOwner {
    let port = running.port();
    let holders = match health::loopback_holders(port).await {
        Ok(h) => h,
        Err(e @ health::HoldersError::Hidden(_)) => return PortOwner::Foreign(e.to_string()),
        Err(e) => return PortOwner::Unknown(e.to_string()),
    };
    judge(port, &holders, &tree_of(running.pid()), alive, whose)
}

/// Who `holders`, the PIDs that listen on `port`, are for the process tree `tree`.
fn judge(
    port: u16,
    holders: &[u32],
    tree: &[u32],
    alive: impl Fn(u32) -> bool,
    whose: &str,
) -> PortOwner {
    if let Some(pid) = holders.iter().find(|p| !tree.contains(p) && alive(**p)) {
        return PortOwner::Foreign(format!(
            "port {port} is served by pid {pid}, which is not this {whose}'s"
        ));
    }
    match holders.iter().find(|p| !alive(**p)) {
        // it ended since `ss` named it: a crash under way, not another owner of the port
        Some(pid) => PortOwner::Unknown(format!(
            "the process that listened on port {port}, pid {pid}, has ended"
        )),
        None => PortOwner::Ours,
    }
}

/// `Ok` only when the port is the helper's own.
pub(super) async fn owns_port(running: &Running) -> Result<(), String> {
    match port_owner(running, "helper").await {
        PortOwner::Ours => Ok(()),
        PortOwner::Foreign(why) | PortOwner::Unknown(why) => Err(why),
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

#[cfg(test)]
mod tests {
    use super::{PortOwner, judge};

    /// The listener's process ends between the `ss` run and the look at the tree: that is a
    /// crash in progress, not another process's port.
    #[test]
    fn a_holder_that_has_ended_is_not_another_owner() {
        let ended = judge(90, &[7], &[1], |_| false, "runtime");
        assert!(matches!(ended, PortOwner::Unknown(_)));
        let other = judge(90, &[7], &[1], |_| true, "runtime");
        assert!(matches!(other, PortOwner::Foreign(_)));
        let ours = judge(90, &[1], &[1], |_| true, "runtime");
        assert!(matches!(ours, PortOwner::Ours));
    }
}
