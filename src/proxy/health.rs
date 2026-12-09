//! Health and status handlers (extracted from `control_api` in T2.3).
use std::sync::Arc;

use axum::{Json, extract::State};

use super::ControlApi;

/// `/v1/status`. Under the daemon, the daemon-state fields come first and today's fields
/// (resident models, endpoint, VRAM/RAM figures, profiles) are kept for existing clients.
pub(super) async fn h_status(State(api): State<Arc<ControlApi>>) -> Json<serde_json::Value> {
    let legacy = serde_json::to_value(api.status().await).unwrap_or_default();
    let Some(src) = &api.status_source else {
        return Json(legacy);
    };
    let mut out = src.status_fields();
    if let serde_json::Value::Object(m) = legacy {
        for (k, v) in m {
            out.entry(k).or_insert(v);
        }
    }
    Json(serde_json::Value::Object(out))
}
pub(super) async fn h_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}
