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
use crate::runtime::helper_board::Unusable;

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
    let target = match board.map_or(Err(Unusable::NoRole), |b| b.endpoint(role, &model)) {
        Ok(t) => t,
        Err(why) => return refusal(why, model, rid),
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

/// The answer to a request that no helper takes.
fn refusal(why: Unusable, model: String, rid: &str) -> Response {
    let (code, message) = match &why {
        Unusable::NoRole => (
            ErrorCode::EndpointNotSupported,
            "no helper of this route's role runs here".to_string(),
        ),
        Unusable::UnknownId => (
            ErrorCode::ModelNotFound,
            format!("unknown model '{model}': no helper of this route's role has this ID"),
        ),
        Unusable::NotReady(why) => (
            ErrorCode::RuntimeUnhealthy,
            format!("helper '{model}' is not ready: {why}"),
        ),
    };
    let mut answer = ApiError::new(code, message).request_id(rid).into_response();
    if matches!(why, Unusable::NotReady(_)) {
        // no upstream was asked: the helper is unavailable, not a bad gateway
        *answer.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        // a configured ID, so it goes on the log line; any other name is the client's text
        answer.extensions_mut().insert(ServedBy(model));
    }
    answer
}
