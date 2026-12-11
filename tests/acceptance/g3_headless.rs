//! G3: the daemon runs with no terminal (REQ-DMN-001/AC1).

use crate::harness::{DAEMON_STATES, Site, Spec, proc_stat};

/// Verifies: REQ-DMN-001/AC1
///
/// `setsid lazyllama daemon </dev/null` with stdout and stderr in files (no pty): the daemon
/// has no controlling terminal, answers `GET /healthz` with 200, and `GET /v1/status` carries a
/// `daemon_state`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_headless_daemon_serves_healthz_and_status_without_a_terminal() {
    let daemon = Site::new(Spec::slow_stream(3, 50)).launch().await;

    let stat = proc_stat(daemon.pid()).expect("daemon process exists");
    assert_eq!(
        stat.tty_nr, 0,
        "the daemon has a controlling terminal: {stat:?}"
    );
    assert_eq!(
        stat.session,
        daemon.pid(),
        "the daemon is not the leader of its own session (setsid): {stat:?}"
    );

    let health = daemon
        .client
        .get(daemon.url("/healthz"))
        .send()
        .await
        .expect("GET /healthz");
    assert_eq!(
        health.status(),
        reqwest::StatusCode::OK,
        "{}",
        daemon.logs()
    );

    let status = daemon.status().await;
    let state = status["daemon_state"].as_str().unwrap_or_default();
    assert!(
        DAEMON_STATES.contains(&state),
        "daemon_state {state:?} is not one of {DAEMON_STATES:?}: {status}"
    );
}
