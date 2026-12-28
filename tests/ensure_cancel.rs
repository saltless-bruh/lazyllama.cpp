#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A client that goes away: a load that has started runs to its end under the ensure lock
//! (DEC-03), and a request that still waits for the lock leaves the queue without a load.
mod common;

use common::{ShortDir, limits};
use fake_llama_server::{Fault, ModelSpec, ModelsShape, Scenario};
use lazyllama::events::{Event, LoadOutcome};
use lazyllama::proxy::{ControlApi, InFlight, UpstreamState, app};
use std::collections::HashMap;
use std::path::PathBuf;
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

/// A router whose warm-up of `A` answers once `answer` exists (`None`: at once); `ready` is the
/// managed runtime's state, when the test drives it.
async fn gated(answer: Option<PathBuf>, ready: Option<watch::Receiver<UpstreamState>>) -> Gated {
    let mut s = Scenario {
        models_shape: ModelsShape::Legacy,
        hold_reply_until: answer,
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
            delay_ms: 0,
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
    // the listener is bound here, so no other process can take the port before the proxy does
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let routes = app(api.clone()).unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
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

/// Verifies: REQ-RT-010/AC1 (DEC-03), REQ-DMN-007/AC1
#[tokio::test]
async fn a_disconnect_during_a_load_keeps_the_lock_until_the_load_ends() {
    let dir = ShortDir::new("ec");
    let answer = dir.0.join("answer");
    let mut g = gated(Some(answer.clone()), None).await;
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
    std::fs::write(&answer, "").unwrap();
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
    let dir = ShortDir::new("ec");
    // never written: only the runtime going down ends this load
    let mut g = gated(Some(dir.0.join("answer")), Some(ready)).await;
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
    let mut g = gated(None, None).await;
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

/// Verifies: REQ-RT-010/AC1 (DEC-03)
///
/// A request that waits for a runtime which does not come up does not hold the load lock: a
/// switch goes through, and the request then goes on behind it.
#[tokio::test]
async fn a_switch_goes_through_while_a_request_waits_for_the_runtime() {
    let (state, ready) = watch::channel(UpstreamState::Starting);
    let mut g = gated(None, Some(ready)).await;
    let client = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{}/v1/ensure", g.base))
            .header("content-type", "application/json")
            .body(r#"{"profile":"A"}"#)
            .send(),
    );
    // the API holds one receiver; a second one is the request waiting for the runtime
    until("the request waits for the runtime", async || {
        state.receiver_count() >= 2
    })
    .await;
    let switch = tokio::time::timeout(Duration::from_secs(5), g.lock.clone().lock_owned())
        .await
        .expect("a waiting request holds the load lock");
    // the switch: the hung runtime ends, the new one starts and becomes healthy
    state.send_replace(UpstreamState::Down);
    state.send_replace(UpstreamState::Starting);
    state.send_replace(UpstreamState::Up);
    assert_eq!(chats(&g), 0, "a load ran beside the switch");
    drop(switch);
    let answer = client.await.unwrap().unwrap();
    assert_eq!(answer.status(), 200, "{answer:?}");
    next(&mut g.events, |e| {
        matches!(e, Event::LoadStarted { .. }).then_some(())
    })
    .await;
}

/// Verifies: REQ-RT-010/AC1 (DEC-03)
///
/// A request that sees the runtime go down while another holds the lock looks again behind it:
/// the change may bring the runtime back.
#[tokio::test]
async fn a_request_that_sees_a_switch_stop_the_runtime_waits_for_the_switch() {
    let (state, ready) = watch::channel(UpstreamState::Starting);
    let g = gated(None, Some(ready)).await;
    let client = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{}/v1/ensure", g.base))
            .header("content-type", "application/json")
            .body(r#"{"profile":"A"}"#)
            .send(),
    );
    until("the request waits for the runtime", async || {
        state.receiver_count() >= 2
    })
    .await;
    let switch = tokio::time::timeout(Duration::from_secs(5), g.lock.clone().lock_owned())
        .await
        .expect("a waiting request holds the load lock");
    state.send_replace(UpstreamState::Down);
    // the request has seen it once its wait is over, and it must then be at the lock
    until("the request saw it", async || state.receiver_count() == 1).await;
    assert!(!client.is_finished(), "answered beside the switch");
    state.send_replace(UpstreamState::Up);
    drop(switch);
    let answer = client.await.unwrap().unwrap();
    assert_eq!(answer.status(), 200, "{answer:?}");
}
