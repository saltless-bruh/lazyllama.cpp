#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.2: the headless daemon serves without a terminal, builds `/v1/status` from its own state,
//! and refuses to run when a listener cannot bind. Real binary, external mode, no runtime.
mod common;

use common::{DaemonProc, free_control_port as free_port, wait_exit};
use std::time::Duration;

/// Verifies: REQ-DMN-001/AC1
#[tokio::test]
async fn setsid_daemon_without_tty_serves_healthz() {
    let d = DaemonProc::start_setsid("");
    let resp = d.wait_healthz(Duration::from_secs(10)).await;
    assert_eq!(resp, 200, "daemon log:\n{}", d.log());
}

/// Verifies: REQ-PRX-015/AC1, REQ-PRX-015/AC2
#[tokio::test]
async fn status_is_built_from_daemon_state() {
    let d = DaemonProc::start_setsid("");
    d.wait_healthz(Duration::from_secs(10)).await;
    let v: serde_json::Value = reqwest::get(d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["daemon_state"], "READY", "{v}");
    assert_eq!(v["api_version"], "1");
    assert!(v["version"].is_string());
    assert_eq!(v["runtime"]["id"], "default");
    assert_eq!(v["runtime"]["mode"], "external");
    assert!(v["runtime"]["commit"].is_null() && v["runtime"]["unknown_reason"].is_string());
    assert!(
        v["resident"].is_object() && v["telemetry"].is_object(),
        "{v}"
    );
    assert_eq!(v["startup_residency"], "on_first_request");
    assert!(v["tasks"].as_array().is_some_and(|t| !t.is_empty()), "{v}");
    // `unavailable` arrived in P4 (T4.9): a list, empty when every profile is usable
    assert_eq!(v["unavailable"], serde_json::json!([]), "{v}");
    for later in ["oracle", "requests", "lab", "remote"] {
        assert!(
            v.get(later).is_none(),
            "`{later}` must be absent until its phase: {v}"
        );
    }
}

/// Verifies: REQ-ERR-005/AC2
#[tokio::test]
async fn occupied_control_port_exits_non_zero() {
    let port = free_port();
    let _holder = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut d = DaemonProc::start_setsid_on(port, "");
    let code = wait_exit(&mut d.child, Duration::from_secs(10)).expect("daemon must exit");
    let log = d.log();
    assert_ne!(code.code(), Some(0), "daemon log:\n{log}");
    assert!(
        log.contains("bind") && log.contains(&port.to_string()),
        "the exit must be the bind failure on {port}, not some other error:\n{log}"
    );
}

/// Verifies: REQ-DMN-011/AC2
#[tokio::test]
async fn external_mode_follows_the_unit_journal_and_managed_mode_does_not() {
    let d = DaemonProc::start_setsid("");
    d.wait_healthz(Duration::from_secs(10)).await;
    let tasks = |v: serde_json::Value| -> Vec<String> {
        v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    let v: serde_json::Value = reqwest::get(d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        tasks(v).contains(&"journal".to_string()),
        "external mode follows the journal"
    );

    let m = common::runtime_rig::start_managed("", &[]);
    m.d.wait_healthz(Duration::from_secs(10)).await;
    let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !tasks(v).contains(&"journal".to_string()),
        "managed mode captures output instead"
    );
}
