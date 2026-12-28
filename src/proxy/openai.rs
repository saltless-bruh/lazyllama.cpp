//! OpenAI-compatible handlers: model list, the ensure-then-forward chat proxy and the
//! default-deny fallback (extracted from `control_api` in T2.3).
use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{Extension, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};

use super::ControlApi;
use super::ensure::{EnsureOutcome, EnsureRequest, ProgressSink};
use super::envelope::oracle_rejected;
use super::streaming::{self, RequestId, content_length, validate_chat_body};
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;

pub(super) async fn h_models(State(api): State<Arc<ControlApi>>) -> Response {
    // OpenAI-compatible model list, so any agent (Pi, OpenCode, ...) pointed at THIS
    // control API as its baseUrl can enumerate models. The ids are the profile ids: the
    // profiles with `serve = true` whose runtime and model are available (REQ-PRX-014/AC1).
    // Nothing the upstream lists on its own (a `default` preset) is passed on (AC3), and an
    // unavailable profile is in `/v1/status` instead (AC2).
    let checks = match api.profile_checks().await {
        Ok(c) => c,
        Err(why) => return ApiError::new(ErrorCode::Internal, why).into_response(),
    };
    let data: Vec<serde_json::Value> = checks
        .into_iter()
        .filter(|(id, check)| check.is_ok() && api.profiles.get(id).is_some_and(|m| m.serve))
        .map(|(id, _)| serde_json::json!({ "id": id, "object": "model", "owned_by": "lazyllama" }))
        .collect();
    Json(serde_json::json!({ "object": "list", "data": data })).into_response()
}

/// OpenAI-compatible POST /v1/chat/completions PROXY with an ensure-then-forward step.
/// Point an IDE/agent (Pi, OpenCode, Cline, ...) at THIS control API as its baseUrl,
/// and every request first makes the requested model resident (idempotent, oracle-
/// gated, evicting the incumbent) and is THEN forwarded to the router, with the reply
/// streamed straight back. This is the path where the agent literally "calls LazyLlama
/// to switch models" — one swap-orchestrating endpoint that works for any agent that
/// speaks the OpenAI chat API. (Agents that don't want the oracle can still point at
/// the router :8080 directly; the router's --models-max 1 auto-swaps on the model id.)
pub(super) async fn h_chat(
    State(api): State<Arc<ControlApi>>,
    Extension(rid): Extension<RequestId>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let rid = rid.0;
    let limit = api.limits.max_body_bytes;
    let body = match api.bodies.read(body, content_length(&headers), limit).await {
        Ok(b) => b,
        Err(e) => return e.answer(&rid),
    };
    // Only the model id is read from the body; the original bytes are what gets forwarded.
    let model = match validate_chat_body(&body) {
        Ok(v) => v.model,
        Err(e) => return e.request_id(&rid).into_response(),
    };

    if let Some(e) = api.refuse_unserved(&model) {
        return e.request_id(&rid).into_response();
    }

    // make it resident before forwarding. Idempotent: AlreadyResident is the fast path.
    let (outcome, in_flight) = api
        .ensure_streaming(
            EnsureRequest {
                profile: model.clone(),
                ..Default::default()
            },
            &ProgressSink::None,
        )
        .await;
    match outcome {
        EnsureOutcome::Bad(e) => {
            return ApiError::new(
                ErrorCode::ModelNotFound,
                format!("unknown model '{model}': {e}"),
            )
            .request_id(&rid)
            .into_response();
        }
        EnsureOutcome::Oom(i) => {
            return oracle_rejected(
                format!(
                    "'{model}' needs ~{:.1}GB VRAM (have {:.1}) / ~{:.1}GB RAM (have {:.1}); refusing to load (would OOM)",
                    i.need_vram_gb, i.total_vram_gb, i.need_ram_gb, i.total_ram_gb
                ),
                &i,
            )
            .request_id(&rid)
            .into_response();
        }
        EnsureOutcome::Err(e) => {
            return ApiError::new(ErrorCode::RuntimeStartFailed, format!("load failed: {e}"))
                .request_id(&rid)
                .into_response();
        }
        EnsureOutcome::Refused(e) => return e.request_id(&rid).into_response(),
        EnsureOutcome::Loaded { .. } | EnsureOutcome::AlreadyResident { .. } => {}
    }

    // the load may have taken a while: the key goes only to a runtime that still is there
    if !api.upstream_up() {
        return ApiError::new(ErrorCode::RuntimeUnhealthy, "the runtime is not running")
            .request_id(&rid)
            .into_response();
    }

    let url = format!("{}/v1/chat/completions", api.router_base);
    let tx = api.tx.clone();
    streaming::forward(
        &api.http,
        &url,
        api.infer_bearer.as_deref(),
        &headers,
        body,
        &rid,
        &api.limits,
        api.client_stall,
        in_flight,
        move |l| {
            // ignored: a full or closed log channel drops the line; logging must never block or fail the caller
            let _ = tx.try_send(Event::LogLine(l));
        },
    )
    .await
}

/// Any path no route claims: `/v1/*` endpoints we do not implement, and everything else (REQ-PRX-020).
pub(super) async fn h_not_supported(
    Extension(rid): Extension<RequestId>,
    uri: axum::http::Uri,
) -> ApiError {
    ApiError::new(
        ErrorCode::EndpointNotSupported,
        format!("{} is not supported", uri.path()),
    )
    .request_id(rid.0)
}
