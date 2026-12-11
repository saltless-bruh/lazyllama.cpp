#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A client that goes away during a model load must not leave the daemon in MODEL_LOADING:
//! the load's end is always reported, even when the request future is dropped.
mod common;

use common::*;
use fake_llama_server::{Fault, ModelSpec, ModelsShape, Scenario};
use lazyllama::events::{Event, LoadOutcome};
use std::time::Duration;

/// Verifies: REQ-DMN-007/AC1
#[tokio::test]
async fn cancelled_load_still_reports_its_end() {
    let mut s = Scenario {
        models_shape: ModelsShape::Legacy,
        ..Scenario::default()
    };
    s.models.push(ModelSpec {
        id: "A".into(),
        loaded: false,
        never_loads: false,
    });
    s.routes
        .insert("POST /v1/chat/completions".into(), Fault::HangBeforeHeaders);
    let mut r = rig(s, None, limits()).await;
    let mut events = r.take_events();
    let req = r
        .http
        .post(format!("{}/v1/ensure", r.base))
        .body(r#"{"profile":"A","force":true}"#)
        .header("content-type", "application/json")
        .timeout(Duration::from_millis(800))
        .send();
    let _ = req.await; // times out: the client is gone mid-load
    let mut started = false;
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ev = tokio::time::timeout_at(end, events.recv())
            .await
            .expect("LoadFinished after the client left")
            .expect("channel open");
        match ev {
            Event::LoadStarted { .. } => started = true,
            Event::LoadFinished { outcome, .. } => {
                assert!(started);
                assert!(
                    matches!(outcome, LoadOutcome::Failed(ref m) if m.contains("cancel")),
                    "{outcome:?}"
                );
                return;
            }
            _ => {}
        }
    }
}
