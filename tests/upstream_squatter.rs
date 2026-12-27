#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! Another process on the runtime's port never gets the upstream key or a request.
mod common;

use common::runtime_rig::{Managed, live_with_marker, start_managed};
use fake_llama_server::{CrashMode, ModelsShape, Recorder, Scenario, serve_on};
use serde_json::Value;
use std::time::{Duration, Instant};

async fn until(m: &Managed, what: &str, mut done: impl AsyncFnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done().await {
        assert!(Instant::now() < end, "never: {what}\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A server that is not the daemon's runtime, on the runtime's port. It answers as a router
/// would and records what it is sent.
async fn squat(port: u16) -> Recorder {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("the port is free for the squatter");
    let scenario = Scenario {
        models_shape: ModelsShape::Legacy,
        ..Scenario::default()
    }
    .with_model("A", true);
    let recorder = Recorder::default();
    tokio::spawn(serve_on(
        listener,
        scenario,
        recorder.clone(),
        CrashMode::DropConnection,
    ));
    recorder
}

fn keyed(r: &Recorder) -> Vec<Value> {
    r.events()
        .into_iter()
        .filter(|e| e["has_authorization"] == true)
        .collect()
}

fn chats(r: &Recorder) -> usize {
    let events = r.events();
    events
        .iter()
        .filter(|e| e["path"] == "/v1/chat/completions")
        .count()
}

async fn status(m: &Managed) -> Value {
    reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn chat(m: &Managed) -> u16 {
    reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Verifies: REQ-SEC-009/AC2
///
/// The port is taken after the daemon found it free and before the runtime binds it: the
/// squatter's answer to `/health` is not taken for the runtime's, and the start fails.
#[tokio::test]
async fn a_squatter_that_takes_the_port_before_the_runtime_binds_gets_no_key() {
    let m = start_managed("no_listen = true\n", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let record = std::path::Path::new(&m.marker).with_file_name("fake-llama-server.record.jsonl");
    until(&m, "the runtime runs", async || {
        std::fs::read_to_string(&record)
            .unwrap()
            .contains("\"kind\":\"argv\"")
    })
    .await;
    let squatter = squat(m.runtime_port).await;
    until(&m, "the daemon has judged the listener", async || {
        m.d.log().contains("RUNTIME_START_FAILED")
            || status(&m).await["runtime"]["health"] == "healthy"
    })
    .await;
    assert!(chat(&m).await >= 500, "a request was served: {}", m.d.log());
    assert_eq!(keyed(&squatter), Vec::<Value>::new(), "{}", m.d.log());
    assert_eq!(chats(&squatter), 0, "a request reached the squatter");
    let log = m.d.log();
    let me = format!("pid {}", std::process::id());
    assert!(
        log.contains("RUNTIME_START_FAILED: port") && log.contains(&me),
        "{log}"
    );
    assert_ne!(status(&m).await["daemon_state"], "READY");
    // the runtime that could not have the port is ended: only the daemon is left
    until(&m, "the runtime tree is ended", async || {
        live_with_marker(&m.marker)
            .iter()
            .all(|p| p.pid == m.d.pid())
    })
    .await;
}

/// Verifies: REQ-SEC-009/AC2
///
/// After a deliberate stop the port is anyone's: nothing the daemon does by itself or for a
/// client sends the key there.
#[tokio::test]
async fn a_squatter_on_the_port_of_a_stopped_runtime_gets_no_key() {
    let m = start_managed("", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(&m, "the runtime is healthy", async || {
        status(&m).await["runtime"]["health"] == "healthy"
    })
    .await;
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let admin = |path: &str, body: &'static str| {
        reqwest::Client::new()
            .post(m.d.url(path))
            .bearer_auth(token.trim())
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    let stopped = admin("/admin/runtime/stop", "").await.unwrap();
    assert_eq!(stopped.status(), 200);
    let squatter = squat(m.runtime_port).await;
    assert!(chat(&m).await >= 500);
    status(&m).await;
    admin("/admin/hotswap", r#"{"model":"A","use_key":true}"#)
        .await
        .unwrap();
    // the model list is polled every 5 s: one full period, so that a poll has had its turn
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(keyed(&squatter), Vec::<Value>::new(), "{}", m.d.log());
    assert_eq!(chats(&squatter), 0, "a request reached the squatter");
}
