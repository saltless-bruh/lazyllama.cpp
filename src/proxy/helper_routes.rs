//! `POST /v1/embeddings` and `POST /v1/rerank` (REQ-PRX-021, DEC-18): the request goes to the
//! helper that `model` names, byte for byte, and its answer comes back the same way. Nothing
//! here touches the main runtime: no ensure lock, no in-flight slot, no wait for its readiness.
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Extension, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use super::ControlApi;
use super::streaming::{self, RequestId, content_length, read_body_limited, validate_chat_body};
use crate::config::HelperRole;
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;
use crate::runtime::helper_board::{HelperBoard, HelperEndpoint, HelperStatus};

/// The helper that a request went to, for the request log line.
#[derive(Debug, Clone)]
pub(super) struct ServedBy(String);

impl ServedBy {
    /// What the log line of this answer ends with: ` helper=<id>`, or nothing.
    pub(super) fn suffix(answer: &Response) -> String {
        let served = answer.extensions().get::<ServedBy>();
        served.map_or_else(String::new, |s| format!(" helper={}", s.0))
    }
}

pub(super) async fn h_embeddings(
    State(api): State<Arc<ControlApi>>,
    Extension(rid): Extension<RequestId>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let route = (HelperRole::Embedding, "/v1/embeddings");
    to_helper(&api, route, &rid.0, &headers, body).await
}

pub(super) async fn h_rerank(
    State(api): State<Arc<ControlApi>>,
    Extension(rid): Extension<RequestId>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let route = (HelperRole::Rerank, "/v1/rerank");
    to_helper(&api, route, &rid.0, &headers, body).await
}

async fn to_helper(
    api: &ControlApi,
    (role, path): (HelperRole, &str),
    rid: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let limit = api.limits.max_body_bytes;
    let body = match read_body_limited(body, content_length(headers), limit).await {
        Ok(b) => b,
        Err(e) => return e.request_id(rid).into_response(),
    };
    // Only the model is read, by the same rule as for chat; the original bytes are forwarded.
    let model = match validate_chat_body(&body) {
        Ok(v) => v.model,
        Err(e) => return e.request_id(rid).into_response(),
    };
    let board = api.status_source.as_ref().and_then(|s| s.helpers());
    let target = match find(board, role, &model) {
        Ok(t) => t,
        Err(e) => {
            let not_ready = e.code == ErrorCode::RuntimeUnhealthy;
            let mut answer = e.request_id(rid).into_response();
            // no upstream was asked: the helper is unavailable, not a bad gateway
            if not_ready {
                *answer.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            }
            return answer;
        }
    };
    let url = format!("http://127.0.0.1:{}{path}", target.port);
    let tx = api.tx.clone();
    // the client's credentials are dropped there, and the helper's own key is sent
    let mut answer = streaming::forward(
        &api.http,
        &url,
        Some(&target.key),
        headers,
        body,
        rid,
        &api.limits,
        None,
        move |l| {
            // ignored: a full or closed log channel drops the line; logging must never block or fail the caller
            let _ = tx.try_send(Event::LogLine(l));
        },
    )
    .await;
    answer.extensions_mut().insert(ServedBy(model));
    answer
}

/// The endpoint of the helper `id` of `role`, taken while it is ready and healthy.
fn find(
    board: Option<&HelperBoard>,
    role: HelperRole,
    id: &str,
) -> Result<HelperEndpoint, ApiError> {
    // no board, or none of the role: external mode starts no helper
    let board = board.filter(|b| b.has_role(role)).ok_or_else(|| {
        ApiError::new(
            ErrorCode::EndpointNotSupported,
            "no helper of this route's role runs here",
        )
    })?;
    let status = board.get(id).filter(|s| s.role == role).ok_or_else(|| {
        ApiError::new(
            ErrorCode::ModelNotFound,
            format!("unknown model '{id}': no helper of this route's role has this ID"),
        )
    })?;
    board
        .ready_endpoint(id)
        .ok_or_else(|| not_usable(id, &status))
}

/// The state and the reason as `/v1/status` gives them: they hold no host path and no key.
fn not_usable(id: &str, s: &HelperStatus) -> ApiError {
    let state = serde_json::json!(s.state);
    let why = s.reason.as_deref().or(s.health.as_deref());
    ApiError::new(
        ErrorCode::RuntimeUnhealthy,
        format!(
            "helper '{id}' is not ready: state {}, {}",
            state.as_str().unwrap_or("unknown"),
            why.unwrap_or("no reason known")
        ),
    )
}
