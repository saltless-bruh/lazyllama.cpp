//! A load whose worker process died is reported at once (gate verification G4-fix-1, item 32).
//! The fake does what upstream `8cef8201a` did on the host: the worker exits, stays a zombie,
//! and the router lists the load as `loading` until it is told to unload.
use super::{Opts, World};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const DIES: &str = "worker_loads = { P1 = \"dies\" }";
const STUCK: &str = "worker_loads = { P1 = \"dies_stuck\" }";
const SLOW: &str = "worker_loads = { P1 = \"slow\" }";
/// A second profile and model, whose worker does not die.
const SECOND_MODEL: &str = "[[models]]\nid = \"P2\"\n\n[worker_loads]\nP1 = \"dies\"";
const SECOND_PROFILE: &str = "[profiles.P2]\nruntime = \"main\"\nmodel = \"@MODEL@\"\n\
                              est_vram_gb = 1.0\nest_ram_gb = 1.0\n";

async fn chat(w: &World, model: &str) -> (u16, Value, Duration) {
    let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    let start = Instant::now();
    let r = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .unwrap_or_else(|e| panic!("no answer: {e}\n{}", w.d.log()));
    let status = r.status().as_u16();
    let v = r.json().await.unwrap_or(Value::Null);
    (status, v, start.elapsed())
}

fn assert_start_failed(w: &World, status: u16, v: &Value) {
    assert_eq!(status, 502, "{v}\n{}", w.d.log());
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED", "{v}");
}

#[tokio::test]
async fn a_load_whose_worker_died_fails_at_once_and_the_next_model_loads() {
    let w = World::up(Opts {
        main_faults: SECOND_MODEL,
        extra: SECOND_PROFILE,
        ..Opts::default()
    })
    .await;
    let (status, v, took) = chat(&w, "P1").await;
    assert_start_failed(&w, status, &v);
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert_eq!(w.count("main", "request", "/models/unload"), 1);
    let log = w.d.log();
    assert!(
        log.contains("the worker process of P1 ended while the router still lists the load"),
        "{log}"
    );
    let (status, v, _) = chat(&w, "P2").await;
    assert_eq!(status, 200, "{v}\n{}", w.d.log());
}

#[tokio::test]
async fn an_unload_that_does_not_help_still_ends_the_load_with_an_error() {
    let w = World::up(Opts {
        main_faults: STUCK,
        ..Opts::default()
    })
    .await;
    let (status, v, took) = chat(&w, "P1").await;
    assert_start_failed(&w, status, &v);
    assert!(
        v.to_string()
            .contains("the worker process ended during the load"),
        "{v}"
    );
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert_eq!(w.count("main", "request", "/models/unload"), 1);
}

#[tokio::test]
async fn a_slow_load_with_a_live_worker_and_an_old_zombie_is_not_ended() {
    let w = World::up(Opts {
        main_faults: SLOW,
        ..Opts::default()
    })
    .await;
    let (status, v, took) = chat(&w, "P1").await;
    assert_eq!(status, 200, "{v}\n{}", w.d.log());
    assert!(took > Duration::from_secs(2), "{took:?}");
    assert_eq!(w.count("main", "request", "/models/unload"), 0);
}

#[tokio::test]
async fn validate_of_a_build_whose_worker_dies_fails_and_restores_at_once() {
    let w = World::up(Opts {
        cand_faults: DIES,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let start = Instant::now();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 6, "{v}\n{}", w.d.log());
    assert_eq!(v["pass"], false, "{v}");
    assert_eq!(v["restored"], "restored", "{v}");
    w.restored().await;
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "{:?}",
        start.elapsed()
    );
    w.gone(&w.cand_bin()).await;
}
