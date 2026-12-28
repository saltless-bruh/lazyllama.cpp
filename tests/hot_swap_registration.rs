#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! The TUI hot-swap against a router that runs with `--no-models-autoload`: when it falls back
//! to the load endpoint, and what it records as the daemon's own model (REQ-RT-022/AC1, AC3).
use fake_llama_server::{Fault, Scenario};
use lazyllama::hotswap::warm_load_registered;
use lazyllama::proxy::UpstreamState;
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
    warm_load_registered("127.0.0.1", fake.addr.port(), None, model, loaded, None).await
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

/// Verifies: REQ-SEC-009/AC1
///
/// The poll for the load carries the router key: it ends when the runtime stops being `Up`.
#[tokio::test]
async fn a_hot_swap_poll_ends_when_the_runtime_is_no_longer_up() {
    let mut scenario = refusing(400);
    scenario.models[1].never_loads = true;
    let fake = fake_llama_server::spawn(scenario).await;
    let (state, ready) = watch::channel(UpstreamState::Up);
    let port = fake.addr.port();
    let swap = tokio::spawn(async move {
        warm_load_registered("127.0.0.1", port, None, "B", None, Some(ready)).await
    });
    while load_calls(&fake) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    state.send_replace(UpstreamState::Starting);
    let done = tokio::time::timeout(Duration::from_secs(10), swap)
        .await
        .expect("the hot-swap still polls")
        .unwrap();
    assert!(done.is_err(), "{done:?}");
}
