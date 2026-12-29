#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.5 in the running daemon: the load path with `--no-models-autoload`, and the reconcile of
//! a model that the daemon did not load (REQ-RT-022/AC1, AC3). Real daemon, real runtime guard,
//! `fake-llama-server` as the router.
mod common;

use common::runtime_rig::{Managed, start_managed_no_autoload};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SCENARIO: &str = "[[models]]\nid = \"A\"\n\n[[models]]\nid = \"B\"\n";

async fn status(m: &Managed) -> Value {
    reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn until<F: Fn(&Value) -> bool>(m: &Managed, what: &str, f: F) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let s = status(m).await;
        if f(&s) {
            return;
        }
        assert!(Instant::now() < end, "never {what}: {s}\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn ready(m: &Managed) {
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(m, "READY with a healthy runtime", |s| {
        s["daemon_state"] == "READY" && s["runtime"]["health"] == "healthy"
    })
    .await;
}

/// The fake's own record file (beside the router.ini the rig made).
fn records(m: &Managed) -> Vec<Value> {
    let dir = PathBuf::from(&m.marker);
    std::fs::read_to_string(dir.parent().unwrap().join("fake-llama-server.record.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn requests(m: &Managed, path: &str) -> Vec<Value> {
    records(m)
        .into_iter()
        .filter(|e| e["kind"] == "request" && e["path"] == path)
        .collect()
}

/// The runtime's own key: only the daemon and this test (a "client behind its back") know it.
fn runtime_key(m: &Managed) -> String {
    let p = m.d.runtime_dir().join("lazyllama/runtime.key");
    std::fs::read_to_string(p).unwrap().trim().to_string()
}

async fn direct(m: &Managed, method: &str, path: &str, body: Value) -> Value {
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{}{path}", m.runtime_port);
    let req = if method == "GET" {
        c.get(url)
    } else {
        c.post(url).json(&body)
    };
    req.bearer_auth(runtime_key(m))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap_or(Value::Null)
}

async fn loaded_in_runtime(m: &Managed) -> Vec<String> {
    let v = direct(m, "GET", "/models", Value::Null).await;
    lazyllama::runtime::router::ready_ids(&v)
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn a_chat_for_an_unloaded_profile_loads_through_models_load_and_streams() {
    let m = start_managed_no_autoload(SCENARIO);
    ready(&m).await;
    let r = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","stream":true,"messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", m.d.log());
    let body = r.text().await.unwrap();
    assert!(body.contains("Hello") && body.contains("[DONE]"), "{body}");
    // the runtime was started with the flag, refused the warm request, and loaded A on request
    assert_eq!(
        records(&m)
            .iter()
            .filter(|e| e["kind"] == "autoload_refused")
            .count(),
        1,
        "the runtime autoloaded nothing"
    );
    let loads = requests(&m, "/models/load");
    assert_eq!(loads.len(), 1, "{loads:?}");
    assert_eq!(
        serde_json::from_str::<Value>(loads[0]["body"].as_str().unwrap()).unwrap(),
        json!({"model": "A"})
    );
    assert_eq!(loaded_in_runtime(&m).await, ["A"]);
}

/// Verifies: REQ-RT-022/AC3
#[tokio::test]
async fn a_model_loaded_behind_the_daemons_back_is_degraded_and_unloaded() {
    let m = start_managed_no_autoload(SCENARIO);
    ready(&m).await;
    // A is loaded through the daemon
    let r = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", m.d.log());
    // B is loaded straight at the runtime
    direct(&m, "POST", "/models/load", json!({"model": "B"})).await;
    assert_eq!(loaded_in_runtime(&m).await, ["A", "B"]);
    // the daemon notices on its next health tick: anomaly, DEGRADED, unload of exactly B
    until(&m, "DEGRADED", |s| s["daemon_state"] == "DEGRADED").await;
    let log = m.d.log();
    assert!(
        log.contains("ANOMALY") && log.contains("\"B\""),
        "anomaly logged:\n{log}"
    );
    let unloads: Vec<Value> = requests(&m, "/models/unload")
        .iter()
        .map(|e| serde_json::from_str(e["body"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(unloads, [json!({"model": "B"})]);
    assert_eq!(
        loaded_in_runtime(&m).await,
        ["A"],
        "A, the daemon's own, stays"
    );
    // and it recovers once nothing foreign is left
    until(&m, "READY again", |s| s["daemon_state"] == "READY").await;
    assert_eq!(
        requests(&m, "/models/unload").len(),
        1,
        "A was never unloaded: {:?}",
        requests(&m, "/models/unload")
    );
}

/// A model that the router holds when it first answers is what its own preset loaded at
/// start: the daemon started that runtime, so it is not foreign.
///
/// Verifies: REQ-RT-022/AC3
#[tokio::test]
async fn a_model_resident_at_runtime_start_is_not_foreign() {
    let m = start_managed_no_autoload(
        "[[models]]\nid = \"A\"\nloaded = true\n\n[[models]]\nid = \"B\"\n",
    );
    ready(&m).await;
    tokio::time::sleep(Duration::from_secs(5)).await; // more than two health ticks
    assert_eq!(status(&m).await["daemon_state"], "READY", "{}", m.d.log());
    assert!(requests(&m, "/models/unload").is_empty());
    assert_eq!(loaded_in_runtime(&m).await, ["A"]);
}
