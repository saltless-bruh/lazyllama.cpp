#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A client that goes away: a load that has started runs to its end under the ensure lock
//! (DEC-03), and a request that still waits for the lock leaves the queue without a load.
mod common;

use common::limits;
use fake_llama_server::{Fault, ModelSpec, ModelsShape, Scenario};
use lazyllama::events::{Event, LoadOutcome};
use lazyllama::proxy::{ControlApi, InFlight, UpstreamState, serve};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, watch};

/// The proxy over a fake router with one model, with the ensure lock in the test's hand.
struct Gated {
    api: Arc<ControlApi>,
    lock: Arc<Mutex<()>>,
    events: mpsc::Receiver<Event>,
    fake: fake_llama_server::Handle,
    base: String,
}

/// A router whose warm-up of `A` answers after `load_ms`; `ready` is the managed runtime's
/// state, when the test drives it.
async fn gated(load_ms: u64, ready: Option<watch::Receiver<UpstreamState>>) -> Gated {
    let mut s = Scenario {
        models_shape: ModelsShape::Legacy,
        ..Scenario::default()
    };
    s.models.push(ModelSpec {
        id: "A".into(),
        loaded: false,
        never_loads: false,
    });
    s.routes.insert(
        "POST /v1/chat/completions".into(),
        Fault::Chunks {
            items: vec!["x".into()],
            delay_ms: load_ms,
        },
    );
    let fake = fake_llama_server::spawn(s).await;
    let (tx, events) = mpsc::channel(256);
    let lock = Arc::new(Mutex::new(()));
    let api = ControlApi::new(
        HashMap::from([("A".to_string(), common::profile())]),
        fake.base_url(),
        None,
        None,
        0.0,
        0.0,
        tx,
    )
    .unwrap()
    .limits(limits())
    .unwrap()
    .gate(lock.clone(), InFlight::new());
    let api = match ready {
        Some(rx) => api.upstream_ready(rx),
        None => api,
    };
    let api = Arc::new(api);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    tokio::spawn(serve(api.clone(), ([127, 0, 0, 1], port).into()));
    let base = format!("http://127.0.0.1:{port}");
    until("the proxy listens", async || {
        reqwest::get(format!("{base}/healthz")).await.is_ok()
    })
    .await;
    Gated {
        api,
        lock,
        events,
        fake,
        base,
    }
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done().await {
        assert!(tokio::time::Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The next event that `want` picks.
async fn next<T>(events: &mut mpsc::Receiver<Event>, want: impl Fn(Event) -> Option<T>) -> T {
    let found = async {
        loop {
            if let Some(t) = want(events.recv().await.expect("channel open")) {
                return t;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), found)
        .await
        .expect("the event")
}

fn chats(g: &Gated) -> usize {
    let requests = g.fake.recorder.events();
    requests
        .iter()
        .filter(|e| e["path"] == "/v1/chat/completions" && e["method"] == "POST")
        .count()
}

/// Verifies: REQ-RT-010/AC1 (DEC-03), REQ-DMN-007/AC1, REQ-PRX-006/AC1
#[tokio::test]
async fn a_disconnect_during_a_load_keeps_the_lock_until_the_load_ends() {
    let mut g = gated(3000, None).await;
    let client = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{}/v1/chat/completions", g.base))
            .header("content-type", "application/json")
            .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
            .send(),
    );
    next(&mut g.events, |e| {
        matches!(e, Event::LoadStarted { .. }).then_some(())
    })
    .await;
    client.abort(); // the client closes its connection in the middle of the load
    until("the request is dropped", async || {
        g.api.request_counts().active == 0
    })
    .await;
    assert!(
        g.lock.try_lock().is_err(),
        "the lock is free while the router still loads"
    );
    let outcome = next(&mut g.events, |e| match e {
        Event::LoadFinished { outcome, .. } => Some(outcome),
        _ => None,
    })
    .await;
    assert!(matches!(outcome, LoadOutcome::Ok), "{outcome:?}");
    let active = next(&mut g.events, |e| match e {
        Event::ActiveModelSet(id) => Some(id),
        _ => None,
    })
    .await;
    assert_eq!(active, "A");
    let _free = g.lock.lock().await;
    assert_eq!(
        chats(&g),
        1,
        "only the warm-up: the request of a gone client is not sent"
    );
}

/// Verifies: REQ-DMN-007/AC1
#[tokio::test]
async fn a_load_ends_and_frees_the_lock_when_the_runtime_goes_down() {
    let (state, ready) = watch::channel(UpstreamState::Up);
    let mut g = gated(60_000, Some(ready)).await;
    let client = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{}/v1/ensure", g.base))
            .header("content-type", "application/json")
            .body(r#"{"profile":"A"}"#)
            .send(),
    );
    next(&mut g.events, |e| {
        matches!(e, Event::LoadStarted { .. }).then_some(())
    })
    .await;
    state.send_replace(UpstreamState::Down);
    let outcome = next(&mut g.events, |e| match e {
        Event::LoadFinished { outcome, .. } => Some(outcome),
        _ => None,
    })
    .await;
    assert!(matches!(outcome, LoadOutcome::Failed(_)), "{outcome:?}");
    let answer = client.await.unwrap().unwrap();
    assert!(answer.status().is_server_error(), "{answer:?}");
    let _free = g.lock.lock().await;
}

/// The client of `request` leaves while it waits for the ensure lock, which the test holds.
async fn leaves_the_queue_without_a_load(path: &str) {
    let mut g = gated(0, None).await;
    let held = g.lock.clone().lock_owned().await;
    let http = reqwest::Client::new();
    let request = match path {
        "/v1/ensure" => http
            .post(format!("{}{path}", g.base))
            .header("content-type", "application/json")
            .body(r#"{"profile":"A"}"#),
        _ => http.get(format!("{}{path}?profile=A", g.base)),
    };
    let client = tokio::spawn(async move {
        let response = request.send().await.unwrap();
        response.bytes().await
    });
    until("the request waits", async || {
        g.api.request_counts().queued == 1
    })
    .await;
    client.abort();
    until("the request leaves the queue", async || {
        g.api.request_counts().queued == 0
    })
    .await;
    drop(held);
    let _after = g.lock.lock().await; // FIFO: anything still waiting has had its turn
    assert_eq!(
        chats(&g),
        0,
        "{path}: a load ran for a client that had left"
    );
    while let Ok(e) = g.events.try_recv() {
        assert!(!matches!(e, Event::LoadStarted { .. }), "{path}");
    }
}

#[tokio::test]
async fn a_stream_client_that_leaves_the_queue_causes_no_load() {
    leaves_the_queue_without_a_load("/v1/ensure/stream").await;
}

#[tokio::test]
async fn an_ensure_client_that_leaves_the_queue_causes_no_load() {
    leaves_the_queue_without_a_load("/v1/ensure").await;
}
