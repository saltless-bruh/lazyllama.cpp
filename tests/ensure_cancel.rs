#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A client that goes away: a load that has started runs to its end under the ensure lock
//! (DEC-03), and a request that still waits for the lock leaves the queue without a load.
mod common;

use common::{ShortDir, limits};
use fake_llama_server::{Fault, ModelSpec, ModelsShape, Scenario};
use lazyllama::events::{Event, LoadOutcome};
use lazyllama::proxy::{
    ControlApi, EnsureOutcome, EnsureRequest, InFlight, ProfileMeta, ProgressSink, UpstreamState,
    app,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, watch};

/// Zero estimates and zero reserves: the oracle passes on any host, with a GPU or without one.
fn fits() -> ProfileMeta {
    ProfileMeta {
        est_vram_gb: Some(0.0),
        est_ram_gb: Some(0.0),
        ..common::profile()
    }
}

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
    over(s, &["A"], ready).await
}

/// The proxy over the fake router that plays `s`, with the profiles `ids`.
async fn over(s: Scenario, ids: &[&str], ready: Option<watch::Receiver<UpstreamState>>) -> Gated {
    let fake = fake_llama_server::spawn(s).await;
    let (tx, events) = mpsc::channel(256);
    let lock = Arc::new(Mutex::new(()));
    let api = ControlApi::new(
        ids.iter()
            .map(|id| (id.to_string(), fits()))
            .collect::<HashMap<_, _>>(),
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

/// A router that loads through `POST /models/load`, and ends a load once `loads_end` exists.
async fn polled(loads_end: PathBuf, ready: watch::Receiver<UpstreamState>) -> Gated {
    let mut s = Scenario {
        models_shape: ModelsShape::Legacy,
        hold_loads_until: Some(loads_end),
        ..Scenario::default()
    }
    .with_model("A", false)
    .with_model("B", false);
    s.routes.insert(
        "POST /v1/chat/completions".into(),
        Fault::Status {
            code: 400,
            body: "{}".into(),
        },
    );
    over(s, &["A", "B"], Some(ready)).await
}

fn ensure(g: &Gated, profile: &str) -> tokio::task::JoinHandle<u16> {
    let request = reqwest::Client::new()
        .post(format!("{}/v1/ensure", g.base))
        .header("content-type", "application/json")
        .body(format!(r#"{{"profile":"{profile}"}}"#));
    tokio::spawn(async move { request.send().await.unwrap().status().as_u16() })
}

/// The requests that the router has received.
fn received(g: &Gated) -> usize {
    g.fake.recorder.of_kind("request").len()
}

fn load_posts(g: &Gated) -> usize {
    let requests = g.fake.recorder.of_kind("request");
    requests
        .iter()
        .filter(|e| e["path"] == "/models/load")
        .count()
}

/// Verifies: REQ-RT-010/AC1 (DEC-03)
///
/// The runtime lives but cannot be shown to be healthy for a while, during a load: nothing is
/// sent to it, the load keeps the lock, and it goes on when the runtime is `Up` again. Another
/// model is loaded only after it.
#[tokio::test]
async fn a_load_waits_out_a_runtime_that_is_not_shown_to_be_up() {
    let dir = ShortDir::new("ec");
    let loads_end = dir.0.join("loaded");
    let (state, ready) = watch::channel(UpstreamState::Up);
    let mut g = polled(loads_end.clone(), ready).await;
    let a = ensure(&g, "A");
    until("A is polled", async || {
        load_posts(&g) == 1 && received(&g) >= 4
    })
    .await;
    state.send_replace(UpstreamState::Starting);
    // a poll that was on its way may still arrive
    tokio::time::sleep(Duration::from_millis(300)).await;
    let quiet = received(&g);
    let b = ensure(&g, "B");
    until("B waits", async || g.api.request_counts().queued >= 1).await;
    // several poll periods, in which nothing may be sent
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(received(&g), quiet, "a request was sent in the gap");
    assert!(!a.is_finished(), "the load of A was abandoned");
    assert!(g.lock.try_lock().is_err(), "the lock of A's load is free");
    state.send_replace(UpstreamState::Up);
    until("A is polled again", async || received(&g) > quiet).await;
    assert_eq!(load_posts(&g), 1, "B loads beside A");
    std::fs::write(&loads_end, "").unwrap();
    assert_eq!(a.await.unwrap(), 200);
    assert_eq!(b.await.unwrap(), 200);
    let ends = |e: Event| match e {
        Event::LoadStarted { profile } => Some(format!("start {profile}")),
        Event::LoadFinished { profile, outcome } => Some(format!("end {profile} {outcome:?}")),
        _ => None,
    };
    let mut order = Vec::new();
    for _ in 0..4 {
        order.push(next(&mut g.events, ends).await);
    }
    assert_eq!(order, ["start A", "end A Ok", "start B", "end B Ok"]);
}

/// Let the spawned request run until `done`. The test never sleeps, so the paused clock moves
/// only when the test advances it.
async fn run_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never: {what}");
}

/// Verifies: REQ-RT-010/AC1 (DEC-03)
///
/// Each start of the runtime has the whole load time for a request that waits for it, also
/// after that request has waited behind another. All its waits for starts together are bounded.
#[tokio::test(start_paused = true)]
async fn each_start_is_waited_for_and_all_of_them_together_are_bounded() {
    const LOAD: Duration = Duration::from_secs(300); // `model_load_ms`
    let (state, ready) = watch::channel(UpstreamState::Starting);
    let (tx, _events) = mpsc::channel(256);
    let lock = Arc::new(Mutex::new(()));
    let api = ControlApi::new(
        HashMap::from([("A".to_string(), fits())]),
        "http://127.0.0.1:1".into(), // never asked: the runtime is never `Up` without the lock
        None,
        None,
        0.0,
        0.0,
        tx,
    )
    .unwrap()
    .gate(lock.clone(), InFlight::new())
    .upstream_ready(ready);
    let request = tokio::spawn(async move {
        let request: EnsureRequest = serde_json::from_str(r#"{"profile":"A"}"#).unwrap();
        match api.ensure(request, &ProgressSink::None).await {
            EnsureOutcome::Err(e) => e,
            other => panic!("{:?}", std::mem::discriminant(&other)),
        }
    });
    let waiting = || state.receiver_count() == 2;
    run_until("it waits for the start", waiting).await;
    // the first start takes 2/3 of the load time, then another holds the lock for as long
    tokio::time::advance(LOAD * 2 / 3).await;
    let held = lock.clone().lock_owned().await;
    state.send_replace(UpstreamState::Up);
    run_until("it has seen the start", || state.receiver_count() == 1).await;
    tokio::time::advance(LOAD * 2 / 3).await;
    state.send_replace(UpstreamState::Starting);
    drop(held);
    run_until("it waits for the second start", || {
        waiting() || request.is_finished()
    })
    .await;
    assert!(
        !request.is_finished(),
        "the second start was not waited for"
    );
    tokio::time::advance(LOAD - Duration::from_secs(1)).await;
    let held = lock.clone().lock_owned().await;
    state.send_replace(UpstreamState::Up);
    run_until("it has seen the second start", || {
        state.receiver_count() == 1
    })
    .await;
    state.send_replace(UpstreamState::Starting);
    drop(held);
    run_until("it waits for the third start", waiting).await;
    // what is left of the total: twice the load time, less what was waited
    tokio::time::advance(LOAD / 3 + Duration::from_secs(2)).await;
    // before the await: an idle paused clock would go on to the third start's own deadline
    run_until("the total is used up", || request.is_finished()).await;
    let why = request.await.unwrap();
    assert!(why.contains("did not become healthy"), "{why}");
}
