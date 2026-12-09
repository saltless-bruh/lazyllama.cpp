//! G3: clients come and go; the daemon, the runtime and in-flight inference carry on
//! (REQ-DMN-006/AC1, REQ-DMN-005/AC1).

use std::time::Duration;

use crate::harness::{
    ChatStream, Site, Spec, Tui, assert_complete_stream, chat_response, is_alive,
};

/// Pieces and the gap before each: about nine seconds of upstream streaming, long enough for
/// a TUI to start and be driven while the stream is still in flight.
const PIECES: usize = 15;
const GAP_MS: u64 = 600;
const QUIT_BUDGET: Duration = Duration::from_secs(10);
const STREAM_BUDGET: Duration = Duration::from_secs(30);

/// Verifies: REQ-DMN-006/AC1
///
/// A streaming chat client and a TUI are attached to a managed daemon. `q` quits the TUI
/// while the stream is in flight. The TUI exits, the stream still delivers every piece and
/// `[DONE]`, `daemon_state` is the same, and the runtime PID is still the same live process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_tui_quit_mid_stream_leaves_stream_daemon_and_runtime_untouched() {
    let daemon = Site::new(Spec::slow_stream(PIECES, GAP_MS)).launch().await;
    let tree = daemon.wait_runtime().await;
    let stream = ChatStream::open(&daemon).await;

    let mut tui = Tui::spawn(&daemon.site);
    tui.wait_drawn().await;
    let before = daemon.state().await;
    assert!(
        stream.in_flight(),
        "the stream ended before the TUI was up; the test would prove nothing"
    );

    assert!(tui.quit(QUIT_BUDGET).await, "the TUI did not exit with 0");
    assert!(
        stream.in_flight(),
        "the stream ended before the TUI exited; the test would prove nothing"
    );

    let body = stream.finish(STREAM_BUDGET).await;
    assert_complete_stream(&body, &daemon.site.spec.items);
    daemon.assert_unaffected(&tree, &before).await;
}

/// Verifies: REQ-DMN-005/AC1
///
/// One streaming chat client runs. A TUI is killed with SIGKILL, and a second streaming chat
/// client drops its connection mid-stream. The first stream completes with every piece,
/// `daemon_state` is the same, and the runtime PID is unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_sigkill_of_a_tui_and_a_dropped_client_leave_the_daemon_unchanged() {
    let daemon = Site::new(Spec::slow_stream(PIECES, GAP_MS)).launch().await;
    let tree = daemon.wait_runtime().await;
    let stream = ChatStream::open(&daemon).await;

    let mut tui = Tui::spawn(&daemon.site);
    tui.wait_drawn().await;
    let mut second = chat_response(&daemon).await;
    second
        .chunk()
        .await
        .expect("second client's first chunk")
        .expect("second client's body has a first chunk");
    let before = daemon.state().await;

    let tui_pid = tui.pid();
    tui.sigkill();
    assert!(!is_alive(tui_pid), "the TUI survived SIGKILL");
    drop(second);
    assert!(
        stream.in_flight(),
        "the first stream ended before the clients went away; the test would prove nothing"
    );

    let body = stream.finish(STREAM_BUDGET).await;
    assert_complete_stream(&body, &daemon.site.spec.items);
    daemon.assert_unaffected(&tree, &before).await;
}
