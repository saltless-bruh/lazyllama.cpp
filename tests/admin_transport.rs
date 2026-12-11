#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.3: the admin API over a peer-checked Unix socket and over loopback with an admin token.
mod common;

use common::DaemonProc;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

async fn ready(extra: &str) -> DaemonProc {
    let d = DaemonProc::start_setsid(extra);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    d
}

fn dir(d: &DaemonProc) -> PathBuf {
    d.runtime_dir().join("lazyllama")
}

fn admin_token(d: &DaemonProc) -> String {
    std::fs::read_to_string(dir(d).join("admin.token"))
        .unwrap()
        .trim()
        .to_string()
}

fn uds_client(d: &DaemonProc) -> reqwest::Client {
    reqwest::Client::builder()
        .unix_socket(dir(d).join("lazyllama.sock"))
        .build()
        .unwrap()
}

async fn get(req: reqwest::RequestBuilder) -> (u16, serde_json::Value) {
    let r = req.send().await.unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or_default())
}

/// Verifies: REQ-SEC-008/AC1
#[tokio::test]
async fn runtime_dir_0700_socket_0600() {
    let d = ready("").await;
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(dir(&d)), 0o700);
    assert_eq!(mode(dir(&d).join("lazyllama.sock")), 0o600);
    assert_eq!(mode(dir(&d).join("admin.token")), 0o600);
}

/// Verifies: REQ-DMN-003/AC1
#[tokio::test]
async fn uds_session_works_without_token() {
    let d = ready("").await;
    let (code, v) = get(uds_client(&d).get("http://lazyllama/admin/session")).await;
    assert_eq!(code, 200, "{v}");
    assert!(v["host"]["cpu_cores"].as_u64().is_some(), "{v}");
    assert!(v["recent_logs"].is_array(), "{v}");
    let (code, v) = get(uds_client(&d).get("http://lazyllama/v1/status")).await;
    assert_eq!(code, 200, "admin scope includes inference: {v}");
}

/// Verifies: REQ-SEC-007/AC1
#[tokio::test]
async fn loopback_admin_needs_admin_token() {
    let d = ready("").await;
    let http = reqwest::Client::new();
    let (code, _) = get(http.get(d.url("/admin/session"))).await;
    assert_eq!(
        code, 401,
        "no credential, even with no control_token configured"
    );
    let (code, v) = get(http
        .get(d.url("/admin/session"))
        .bearer_auth(admin_token(&d)))
    .await;
    assert_eq!(code, 200, "{v}");
}

/// Verifies: REQ-SEC-007/AC1
#[tokio::test]
async fn inference_key_rejected_on_admin() {
    let d = ready("control_token = \"inference-key-1\"").await;
    let http = reqwest::Client::new();
    let (code, v) = get(http
        .get(d.url("/admin/session"))
        .bearer_auth("inference-key-1"))
    .await;
    assert_eq!(code, 403, "{v}");
    let (code, _) = get(http.get(d.url("/v1/status")).bearer_auth(admin_token(&d))).await;
    assert_eq!(code, 200, "the admin token also grants inference scope");
}

/// Verifies: REQ-SEC-007/AC1
#[tokio::test]
async fn previous_start_token_is_rejected() {
    let mut d = ready("").await;
    let old = admin_token(&d);
    d.respawn();
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let new = admin_token(&d);
    assert_ne!(old, new, "a new token per start");
    let http = reqwest::Client::new();
    let (code, _) = get(http.get(d.url("/admin/session")).bearer_auth(&old)).await;
    assert_eq!(code, 401);
}

/// Verifies: REQ-SEC-008/AC1
#[tokio::test]
async fn daemon_refuses_to_start_without_xdg_runtime_dir() {
    let mut d = DaemonProc::start_with(common::free_control_port(), "", &[("XDG_RUNTIME_DIR", "")]);
    let code = common::wait_exit(&mut d.child, Duration::from_secs(10)).expect("must exit");
    assert_eq!(code.code(), Some(1), "{}", d.log());
    assert!(d.log().contains("XDG_RUNTIME_DIR"), "{}", d.log());
}
