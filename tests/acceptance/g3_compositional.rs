//! G3 compositional scenario (REQ-TST-014/AC1): daemon + managed runtime + CLI + a streaming
//! client + a TUI that is killed mid-stream + daemon death, in one flow.

use std::time::Duration;

use crate::harness::{
    ChatStream, ORPHAN_BUDGET, Site, Spec, Tui, assert_complete_stream, is_alive, wait_all_gone,
};

/// Verifies: REQ-TST-014/AC1, REQ-DMN-001/AC1, REQ-DMN-005/AC1, REQ-CLI-001/AC1, REQ-SVC-002/AC1
///
/// 1. start a headless managed daemon whose runtime forks a worker;
/// 2. `status --json` reports a `daemon_state`;
/// 3. a client starts a slow stream, a TUI attaches, and the TUI is SIGKILLed mid-stream;
/// 4. `status --json` still reports the same `daemon_state`, the stream completes with every
///    piece, and the runtime PID is unchanged;
/// 5. the daemon is SIGKILLed: within 2 s no runtime process remains.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_daemon_cli_stream_and_tui_kill_in_one_flow_then_no_orphans() {
    // 1
    let mut daemon = Site::new(Spec::slow_stream(15, 600).with_worker())
        .launch()
        .await;
    let tree = daemon.wait_runtime().await;

    // 2
    let (code, stdout, stderr) = daemon.site.cli(&["status", "--json"]).await;
    assert_eq!(code.code(), Some(0), "step 2: {stdout} {stderr}");
    let cli_state = |out: &str| -> String {
        serde_json::from_str::<serde_json::Value>(out.trim())
            .unwrap_or_else(|e| panic!("status --json is not JSON ({e}): {out:?}"))["daemon_state"]
            .as_str()
            .unwrap_or_else(|| panic!("no daemon_state in {out:?}"))
            .to_string()
    };
    let initial = cli_state(&stdout);

    // 3
    let stream = ChatStream::open(&daemon).await;
    let mut tui = Tui::spawn(&daemon.site);
    tui.wait_drawn().await;
    let before = daemon.state().await;
    let tui_pid = tui.pid();
    tui.sigkill();
    assert!(!is_alive(tui_pid), "step 3: the TUI survived SIGKILL");
    assert!(
        stream.in_flight(),
        "step 3: the stream ended before the TUI was killed; the flow proves nothing"
    );

    // 4
    let (code, stdout, stderr) = daemon.site.cli(&["status", "--json"]).await;
    assert_eq!(code.code(), Some(0), "step 4: {stdout} {stderr}");
    assert_eq!(
        cli_state(&stdout),
        before,
        "step 4: daemon_state changed after the TUI died (it was {initial} before the stream)"
    );
    let body = stream.finish(Duration::from_secs(30)).await;
    assert_complete_stream(&body, &daemon.site.spec.items);
    daemon.assert_unaffected(&tree, &before).await;

    // 5
    let members = tree.members();
    daemon.sigkill();
    if let Err(alive) = wait_all_gone(&members, ORPHAN_BUDGET).await {
        panic!("step 5: runtime processes survived the daemon by {ORPHAN_BUDGET:?}: {alive:?}");
    }
}
