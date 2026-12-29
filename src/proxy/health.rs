//! Health and status handlers (extracted from `control_api` in T2.3).
use std::sync::Arc;

use axum::{Json, extract::State};

use super::ControlApi;

/// `/v1/status`. Under the daemon, the daemon-state fields come first and today's fields
/// (resident models, endpoint, VRAM/RAM figures, profiles) are kept for existing clients.
pub(super) async fn h_status(State(api): State<Arc<ControlApi>>) -> Json<serde_json::Value> {
    let legacy = serde_json::to_value(api.status().await).unwrap_or_default();
    let mut out = match &api.status_source {
        Some(src) => src.status_fields(),
        None => serde_json::Map::new(),
    };
    if let serde_json::Value::Object(m) = legacy {
        for (k, v) in m {
            out.entry(k).or_insert(v);
        }
    }
    // Profiles that cannot be used, with the reason: an empty list is a measured "none"
    // (REQ-PRX-015/AC2, REQ-PRX-014/AC2).
    match api.unavailable().await {
        Ok(list) => {
            out.insert("unavailable".into(), list.into());
        }
        // not measured: the list is absent and the reason is given, never an empty "none"
        Err(why) => {
            out.insert("unavailable_error".into(), why.into());
        }
    }
    Json(serde_json::Value::Object(out))
}
pub(super) async fn h_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}
