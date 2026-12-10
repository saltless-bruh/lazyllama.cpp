#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A router started with `--api-key` (always so in managed mode, REQ-SEC-009/AC2) answers
//! `/v1/models` only with the key. The proxy must send it there too, or it never sees what is
//! resident and re-loads on every request.
mod common;

use common::*;

/// Verifies: REQ-SEC-009/AC2, REQ-MIG-007/AC1
#[tokio::test]
async fn resident_models_are_read_with_the_upstream_key() {
    let mut s = scenario(raw(&["ok"], 0));
    s.api_key = Some("per-start-key".into());
    let r = rig(s, Some("per-start-key"), limits()).await;
    let v: serde_json::Value = r
        .http
        .get(format!("{}/v1/status", r.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["resident_models"], serde_json::json!(["A"]), "{v}");
}
