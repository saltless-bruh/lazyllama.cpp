#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! The TUI hot-swap against a router that runs with `--no-models-autoload`: when it falls back
//! to the load endpoint, and what it records as the daemon's own model (REQ-RT-022/AC1, AC3).
mod common;

use common::ShortDir;
use fake_llama_server::{Fault, Scenario};
use lazyllama::hotswap::warm_load_registered;
use lazyllama::proxy::{KeyGate, UpstreamState};
use lazyllama::runtime::router::LoadedModels;
use std::time::Duration;
use tokio::sync::watch;

fn refusing(code: u16) -> Scenario {
    Scenario::default()
        .with_model("A", true)
        .with_model("B", false)
        .with_fault(
            "POST /v1/chat/completions",
            Fault::Status {
                code,
                body: "{}".into(),
            },
        )
}

async fn swap(
    fake: &fake_llama_server::Handle,
    model: &str,
    loaded: Option<&LoadedModels>,
) -> Result<(), String> {
    warm_load_registered(
        "127.0.0.1",
        fake.addr.port(),
        None,
        model,
        loaded,
        KeyGate::default(),
    )
    .await
}

fn load_calls(fake: &fake_llama_server::Handle) -> usize {
    fake.recorder
        .of_kind("request")
        .iter()
        .filter(|e| e["path"] == "/models/load")
        .count()
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn a_5xx_on_the_warm_request_is_a_failed_load_with_no_second_attempt() {
    for code in [500u16, 502] {
        let fake = fake_llama_server::spawn(refusing(code)).await;
        let e = swap(&fake, "B", None).await.unwrap_err();
        assert!(e.contains(&code.to_string()), "{e}");
        assert_eq!(load_calls(&fake), 0, "{code}: a failed load is not retried");
        assert_eq!(fake.loaded(), vec!["A"]);
    }
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn a_refusal_400_or_503_loads_through_the_load_endpoint() {
    for code in [400u16, 503] {
        let fake = fake_llama_server::spawn(refusing(code)).await;
        swap(&fake, "B", None).await.unwrap();
        assert_eq!(load_calls(&fake), 1, "{code}");
        assert!(fake.loaded().contains(&"B".to_string()), "{code}");
    }
}

/// Verifies: REQ-RT-022/AC3
#[tokio::test]
async fn a_hot_swap_records_its_model_and_a_failed_one_is_forgotten() {
    let ours = LoadedModels::default();
    ours.add("A");
    let fake = fake_llama_server::spawn(refusing(400)).await;
    swap(&fake, "B", Some(&ours)).await.unwrap();
    assert!(ours.contains("B"), "a hot-swap registers its model");
    assert!(!ours.contains("A"), "the router holds one model: A is gone");

    // a new model whose load fails is not left in the set
    let ours = LoadedModels::default();
    let fake = fake_llama_server::spawn(refusing(500)).await;
    swap(&fake, "B", Some(&ours)).await.unwrap_err();
    assert!(!ours.contains("B"));
}

/// A failed hot-swap to the model that is already resident must not make it look foreign:
/// the next reconcile would unload it while it serves.
///
/// Verifies: REQ-RT-022/AC3
#[tokio::test]
async fn a_failed_hot_swap_to_the_resident_model_keeps_it_the_daemons_own() {
    let ours = LoadedModels::default();
    ours.add("A");
    let fake = fake_llama_server::spawn(refusing(500)).await;
    swap(&fake, "A", Some(&ours)).await.unwrap_err();
    assert!(ours.contains("A"), "A is still resident and still ours");
}
/// A hot-swap of `B` that polls a router which does not end the load.
async fn polling_swap(
    ready: watch::Receiver<UpstreamState>,
    ends: watch::Receiver<u64>,
    loads_end: &std::path::Path,
) -> (
    fake_llama_server::Handle,
    tokio::task::JoinHandle<Result<(), String>>,
) {
    let mut scenario = refusing(400);
    scenario.hold_loads_until = Some(loads_end.to_path_buf());
    let fake = fake_llama_server::spawn(scenario).await;
    let port = fake.addr.port();
    let gate = KeyGate::new(Some(ready), Some(ends));
    let swap = tokio::spawn(async move {
        warm_load_registered("127.0.0.1", port, None, "B", None, gate).await
    });
    until("the load is polled", || {
        load_calls(&fake) == 1 && requests(&fake) >= 4
    })
    .await;
    (fake, swap)
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(tokio::time::Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn requests(fake: &fake_llama_server::Handle) -> usize {
    fake.recorder.of_kind("request").len()
}

async fn ended(swap: tokio::task::JoinHandle<Result<(), String>>) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(10), swap)
        .await
        .expect("the hot-swap did not end")
        .unwrap()
}

/// The poll for the load carries the router key: a runtime that is not `Up` is sent none, and
/// the wait goes on when it is `Up` again.
#[tokio::test]
async fn a_hot_swap_sends_nothing_while_the_runtime_is_not_up_and_then_goes_on() {
    let dir = ShortDir::new("hs"); // removed on drop, also when the test fails
    let loads_end = dir.0.join("loads-end");
    let (state, ready) = watch::channel(UpstreamState::Up);
    let (_ends, ended_rx) = watch::channel(0u64);
    let (fake, swap) = polling_swap(ready, ended_rx, &loads_end).await;
    state.send_replace(UpstreamState::Starting);
    // a poll that was on its way may still arrive
    tokio::time::sleep(Duration::from_millis(300)).await;
    let quiet = requests(&fake);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(requests(&fake), quiet, "a request was sent in the gap");
    assert!(!swap.is_finished(), "the load was abandoned");
    std::fs::write(&loads_end, "").unwrap();
    state.send_replace(UpstreamState::Up);
    assert_eq!(ended(swap).await, Ok(()));
}

/// A crash, and a new instance that is already starting: both end the wait at once.
#[tokio::test]
async fn a_hot_swap_ends_with_the_instance_that_it_asked() {
    let never = std::path::PathBuf::from("/nonexistent/loads-end");
    let (state, ready) = watch::channel(UpstreamState::Up);
    let (_ends, ended_rx) = watch::channel(0u64);
    let (_fake, swap) = polling_swap(ready, ended_rx, &never).await;
    state.send_replace(UpstreamState::Down);
    assert!(ended(swap).await.is_err());

    let (state, ready) = watch::channel(UpstreamState::Up);
    let (ends, ended_rx) = watch::channel(0u64);
    let (_fake, swap) = polling_swap(ready, ended_rx, &never).await;
    // replaced: its `Down` was not seen
    ends.send_modify(|n| *n += 1);
    state.send_replace(UpstreamState::Starting);
    assert!(ended(swap).await.is_err());
}
