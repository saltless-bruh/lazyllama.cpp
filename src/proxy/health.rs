//! Health and status handlers (extracted from `control_api` in T2.3).
use std::sync::Arc;

use axum::{Json, extract::State};

use super::ControlApi;
use super::ensure::StatusOut;

pub(super) async fn h_status(State(api): State<Arc<ControlApi>>) -> Json<StatusOut> {
    Json(api.status().await)
}
pub(super) async fn h_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}
