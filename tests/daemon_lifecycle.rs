#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.8: one daemon per user, SIGTERM drains then cleans up, startup residency, startup time.
mod common;

use common::DaemonProc;
use common::runtime_rig::{live_with_marker, start_managed, start_managed_cfg};
use std::time::{Duration, Instant};

async fn status(d: &DaemonProc) -> serde_json::Value {
    reqwest::get(d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// Verifies: REQ-DMN-008/AC1
#[tokio::test]
async fn second_instance_exits_1_with_pid_and_socket() {
    let d = DaemonProc::start_setsid("");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .arg("daemon")
        .env("HOME", &d.home.0)
        .env("XDG_RUNTIME_DIR", d.runtime_dir())
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("already running"), "{err}");
    assert!(err.contains(&format!("pid {}", d.pid())), "{err}");
    assert!(err.contains("lazyllama.sock"), "{err}");
    assert!(
        !err.contains("bind"),
        "refused by the lock, not by a busy port: {err}"
    );
    assert_eq!(
        status(&d).await["daemon_state"],
        "READY",
        "the first daemon is untouched"
    );
}

/// Verifies: REQ-DMN-009/AC1, REQ-PRX-012/AC1
#[tokio::test]
async fn sigterm_drains_inflight_stream_then_cleans_up() {
    let items: Vec<String> = (0..8).map(|i| format!("\"p{i}\"")).collect();
    let scenario = format!(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = [{}]\ndelay_ms = 250\n",
        items.join(", ")
    );
    let mut m = start_managed(&scenario, &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let end = Instant::now() + Duration::from_secs(15);
    while status(&m.d).await["runtime"]["health"] != "healthy" {
        assert!(Instant::now() < end, "runtime never healthy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut resp = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","stream":true,"messages":[{"role":"user","content":"x"}]}"#)
        .send()
        .await
        .unwrap();
    let mut body = String::from_utf8_lossy(&resp.chunk().await.unwrap().unwrap()).to_string();
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(m.d.pid() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    while let Some(c) = resp.chunk().await.unwrap() {
        body.push_str(&String::from_utf8_lossy(&c));
    }
    for i in 0..8 {
        assert!(
            body.contains(&format!("p{i}")),
            "piece p{i} lost in the drain:\n{body}"
        );
    }
    let code = common::wait_exit(&mut m.d.child, Duration::from_secs(15)).expect("daemon exits");
    assert_eq!(code.code(), Some(0), "{}", m.d.log());
    let dir = m.d.runtime_dir().join("lazyllama");
    assert!(!dir.join("lazyllama.sock").exists(), "socket removed");
    assert!(!dir.join("admin.token").exists(), "token removed");
    assert!(live_with_marker(&m.marker).is_empty(), "runtime stopped");
}

/// Verifies: REQ-DMN-012/AC1, REQ-DMN-012/AC2
#[tokio::test]
async fn preload_profile_loads_at_startup() {
    let m = start_managed_cfg("", "preload_profile = \"A\"");
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let v = status(&m.d).await;
        if v["startup_residency"] == "preloaded" {
            assert_eq!(v["resident"]["profile"], "A", "{v}");
            break;
        }
        assert!(Instant::now() < end, "never preloaded: {v}\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Verifies: REQ-DMN-012/AC2
#[tokio::test]
async fn no_preload_reports_on_first_request() {
    let d = DaemonProc::start_setsid("");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    assert_eq!(status(&d).await["startup_residency"], "on_first_request");
}

/// Verifies: REQ-NFR-004/AC1
#[tokio::test]
async fn daemon_accepts_within_startup_budget() {
    let budget = Duration::from_millis(lazyllama::config::STARTUP_MS);
    // building the fake is test setup: outside the budget
    common::runtime_rig::fake_bin();
    let t = Instant::now();
    let m = start_managed(
        "[routes.\"GET /health\"]\nkind = \"hang_before_headers\"\n",
        &[],
    );
    let end = t + Duration::from_secs(10);
    while reqwest::get(m.d.url("/healthz")).await.is_err() {
        assert!(Instant::now() < end, "never accepted");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let took = t.elapsed();
    assert!(
        took <= budget,
        "first /healthz after {took:?} (budget {budget:?})"
    );
}

/// Verifies: REQ-DMN-008/AC1
#[tokio::test]
async fn restart_after_sigkill_reuses_stale_socket_and_lock() {
    let mut d = DaemonProc::start_setsid("");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    d.respawn(); // SIGKILL leaves the socket file and the lock file behind
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let c = reqwest::Client::builder()
        .unix_socket(d.runtime_dir().join("lazyllama/lazyllama.sock"))
        .build()
        .unwrap();
    let r = c
        .get("http://lazyllama/admin/session")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
}

/// Verifies: REQ-DMN-012/AC1
#[test]
fn unknown_preload_profile_is_invalid_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("c.toml");
    std::fs::write(&cfg, "preload_profile = \"nope\"\n").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .args(["config", "check", "--config"])
        .arg(&cfg)
        .env("HOME", dir.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        !err.contains("unknown key"),
        "the key is known; the profile is not: {err}"
    );
    assert!(
        err.contains("preload_profile") && err.contains("nope"),
        "{err}"
    );
}

/// Verifies: REQ-DMN-009/AC1
#[tokio::test]
async fn sigterm_with_an_attached_event_stream_exits_promptly() {
    let mut d = DaemonProc::start_setsid("");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let c = reqwest::Client::builder()
        .unix_socket(d.runtime_dir().join("lazyllama/lazyllama.sock"))
        .build()
        .unwrap();
    let mut events = c.get("http://lazyllama/admin/events").send().await.unwrap();
    assert_eq!(events.status(), 200);
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(d.pid() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let code = common::wait_exit(&mut d.child, Duration::from_secs(5));
    assert!(
        code.is_some(),
        "an open /admin/events (an attached TUI) held the drain:\n{}",
        d.log()
    );
    while let Ok(Some(_)) = events.chunk().await {}
}
