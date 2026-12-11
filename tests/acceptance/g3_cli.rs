//! G3: the CLI inspects the daemon and never starts one (REQ-CLI-001/AC1, REQ-CLI-003/AC1).

use crate::harness::{
    DAEMON_STATES, Site, Spec, port_is_free, procs_with_cmdline, procs_with_cwd_under,
};

/// Verifies: REQ-CLI-001/AC1
///
/// `lazyllama status --json` against a running daemon exits 0 and prints one JSON object with
/// a `daemon_state` that matches what the daemon's own `/v1/status` reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_status_json_against_a_running_daemon_reports_daemon_state() {
    let daemon = Site::new(Spec::slow_stream(3, 50)).launch().await;
    daemon.wait_runtime().await;

    let (status, stdout, stderr) = daemon.site.cli(&["status", "--json"]).await;
    assert_eq!(
        status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {stderr}\n{}",
        daemon.logs()
    );
    let json: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout is not one JSON value ({e}): {stdout:?}"));
    assert!(json.is_object(), "stdout is not a JSON object: {stdout:?}");
    let state = json["daemon_state"].as_str().unwrap_or_default();
    assert!(
        DAEMON_STATES.contains(&state),
        "daemon_state {state:?} is not one of {DAEMON_STATES:?}: {stdout}"
    );
    assert_eq!(
        state,
        daemon.state().await,
        "the CLI and /v1/status disagree"
    );
}

/// Verifies: REQ-CLI-003/AC1
///
/// With no daemon, `lazyllama status --json` (and the plain form) exits 3 and prints
/// `OFFLINE`. It starts nothing: no process of this site remains, nothing listens on
/// `control_port` or on the runtime port, and no daemon lock or socket appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3_status_with_no_daemon_exits_3_prints_offline_and_starts_nothing() {
    let site = Site::new(Spec::slow_stream(3, 50));

    for args in [&["status", "--json"][..], &["status"][..]] {
        let (status, stdout, stderr) = site.cli(args).await;
        assert_eq!(
            status.code(),
            Some(3),
            "{args:?}: stdout: {stdout}\nstderr: {stderr}"
        );
        assert!(
            stdout.contains("OFFLINE"),
            "{args:?}: stdout has no OFFLINE: {stdout:?}\nstderr: {stderr}"
        );
    }

    assert!(
        port_is_free(site.control_port),
        "something listens on the control port"
    );
    assert!(
        port_is_free(site.runtime_port),
        "something listens on the runtime port"
    );
    assert!(
        procs_with_cmdline(&site.marker).is_empty(),
        "a runtime process was started"
    );
    let leftovers = procs_with_cwd_under(site.home.path());
    assert!(
        leftovers.is_empty(),
        "processes remain after the CLI exited: {leftovers:?}"
    );
    for name in ["lazyllama.sock", "daemon.lock"] {
        assert!(
            !site.xdg.path().join("lazyllama").join(name).exists(),
            "the CLI created {name}"
        );
    }
}
