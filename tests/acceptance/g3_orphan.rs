//! G3: when the daemon goes, the managed runtime tree goes with it (REQ-SVC-002/AC1).

use std::time::Duration;

use crate::harness::{ORPHAN_BUDGET, Site, Spec, procs_with_cmdline, wait_all_gone};

/// How long a graceful stop may take before the daemon has exited (the 2 s budget starts
/// when the daemon has exited).
const TERM_BUDGET: Duration = Duration::from_secs(20);

/// Start a managed daemon whose runtime forks a worker, and return it with the PIDs that must
/// disappear: the router, the worker, and every process in their process groups.
async fn daemon_with_runtime_tree() -> (crate::harness::Headless, Vec<u32>) {
    let daemon = Site::new(Spec::slow_stream(3, 50).with_worker())
        .launch()
        .await;
    let tree = daemon.wait_runtime().await;
    let worker = tree.worker.as_ref().expect("the runtime forked a worker");
    assert_eq!(
        worker.ppid, tree.router.pid,
        "worker is not the router's child"
    );
    let members = tree.members();
    assert!(
        members.contains(&tree.router.pid) && members.contains(&worker.pid),
        "tree members {members:?} lack the router or the worker"
    );
    (daemon, members)
}

async fn assert_tree_gone(members: &[u32], marker: &str, how: &str) {
    if let Err(alive) = wait_all_gone(members, ORPHAN_BUDGET).await {
        panic!("after {how}, runtime processes survived {ORPHAN_BUDGET:?}: {alive:?}");
    }
    let stray = procs_with_cmdline(marker);
    assert!(
        stray.is_empty(),
        "after {how}, processes of this runtime remain: {stray:?}"
    );
}

/// Verifies: REQ-SVC-002/AC1
///
/// SIGKILL the daemon: within 2 s the router, its forked worker, and every process in their
/// process groups are gone (zombies do not count: they hold no VRAM).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_sigkill_of_the_daemon_leaves_no_runtime_process() {
    let (mut daemon, members) = daemon_with_runtime_tree().await;
    daemon.sigkill();
    assert_tree_gone(&members, &daemon.site.marker, "SIGKILL of the daemon").await;
}

/// Verifies: REQ-SVC-002/AC1
///
/// SIGTERM the daemon and wait for it to exit: within 2 s of its exit the whole runtime tree
/// is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_sigterm_of_the_daemon_leaves_no_runtime_process() {
    let (mut daemon, members) = daemon_with_runtime_tree().await;
    assert!(
        daemon.sigterm_and_wait(TERM_BUDGET).await,
        "the daemon did not exit within {TERM_BUDGET:?} of SIGTERM\n{}",
        daemon.logs()
    );
    assert_tree_gone(&members, &daemon.site.marker, "SIGTERM of the daemon").await;
}
