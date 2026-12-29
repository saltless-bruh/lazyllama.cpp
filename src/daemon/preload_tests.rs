// tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! T4.12: status never says "preloaded" while it has no resident profile. The preload, the
//! event hub and a status reader run here one step at a time, so the order is not left to luck.

use super::preload;
use crate::daemon::server::{HostFacts, RuntimeModeName, Shared};
use crate::events::Event;
use crate::proxy::{ControlApi, ProfileMeta, StatusSource};
use fake_llama_server::Scenario;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

fn shared() -> Arc<Shared> {
    Shared::new(
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 8,
            ram_total_gb: 32.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        },
        RuntimeModeName::External,
    )
}

fn status(s: &Shared) -> Value {
    Value::Object(s.status_fields())
}

fn profile(est_vram_gb: f64) -> ProfileMeta {
    ProfileMeta {
        model: "m-7b-Q4_K_M.gguf".into(),
        offload: false,
        est_vram_gb: Some(est_vram_gb),
        est_ram_gb: Some(0.0),
        serve: true,
        server: None,
        files_authoritative: false,
        runtime: None,
        profile: None,
    }
}

/// Run the startup preload of `A` while nobody drains the events, then check the status before
/// and after the hub has seen them.
async fn preload_then_drain(loaded: bool, est_vram_gb: f64) -> Value {
    let fake = fake_llama_server::spawn(Scenario::default().with_model("A", loaded)).await;
    let (tx, mut rx) = mpsc::channel::<Event>(256);
    let profiles = HashMap::from([("A".to_string(), profile(est_vram_gb))]);
    let api = ControlApi::new(profiles, fake.base_url(), None, None, 0.0, 0.0, tx).unwrap();
    let shared = shared();
    preload(Arc::new(api), "A".into(), shared.clone()).await;
    let early = status(&shared);
    assert!(
        early["startup_residency"] != "preloaded" || early["resident"]["profile"] == "A",
        "preloaded with no resident profile: {early}"
    );
    while let Ok(ev) = rx.try_recv() {
        shared.absorb(ev);
    }
    status(&shared)
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test]
async fn a_loaded_preload_is_never_reported_without_its_resident_profile() {
    let v = preload_then_drain(false, 0.0).await;
    assert_eq!(v["startup_residency"], "preloaded", "{v}");
    assert_eq!(v["resident"]["profile"], "A", "{v}");
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test]
async fn an_already_resident_preload_reports_its_resident_profile() {
    let v = preload_then_drain(true, 0.0).await;
    assert_eq!(v["startup_residency"], "preloaded", "{v}");
    assert_eq!(v["resident"]["profile"], "A", "{v}");
}

/// Verifies: REQ-DMN-012/AC2
#[tokio::test]
async fn a_refused_preload_reports_the_failure_and_its_reason() {
    let v = preload_then_drain(false, 1.0e6).await;
    assert_eq!(v["startup_residency"], "preload_failed", "{v}");
    assert!(
        v["startup_residency_reason"]
            .as_str()
            .is_some_and(|r| r.contains("ORACLE_REJECTED")),
        "{v}"
    );
    assert_eq!(v["resident"]["profile"], json!(null), "{v}");
}

/// A status request reads two values that the preload writes one after the other. The test
/// stops the reader between them and writes both: the answer must not be a mix.
///
/// Verifies: REQ-DMN-012/AC1
#[test]
fn a_status_read_that_races_the_preload_is_never_preloaded_without_a_profile() {
    let shared = shared();
    let mut residency = shared.startup_residency.write().unwrap();
    let reader = {
        let s = shared.clone();
        std::thread::spawn(move || status(&s))
    };
    // time for the reader to reach the held lock; if it is slower, the test only proves less
    std::thread::sleep(Duration::from_millis(300));
    shared.absorb(Event::ActiveModelSet("A".into()));
    *residency = "preloaded";
    drop(residency);
    let v = reader.join().unwrap();
    assert!(
        v["startup_residency"] != "preloaded" || v["resident"]["profile"] == "A",
        "preloaded with no resident profile: {v}"
    );
}
