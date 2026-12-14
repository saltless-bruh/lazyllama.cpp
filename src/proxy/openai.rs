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
use super::streaming::{self, RequestId, content_length, read_body_limited, validate_chat_body};
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;

pub(super) async fn h_models(State(api): State<Arc<ControlApi>>) -> Json<serde_json::Value> {
    // OpenAI-compatible model list, so any agent (Pi, OpenCode, ...) pointed at THIS
    // control API as its baseUrl can enumerate models. The ids are the profile ids: the
    // profiles with `serve = true` whose runtime and model are available (REQ-PRX-014/AC1).
    // Nothing the upstream lists on its own (a `default` preset) is passed on (AC3), and an
    // unavailable profile is in `/v1/status` instead (AC2).
    let data: Vec<serde_json::Value> = api
        .profile_checks()
        .await
        .into_iter()
        .filter(|(id, check)| check.is_ok() && api.profiles.get(id).is_some_and(|m| m.serve))
        .map(|(id, _)| serde_json::json!({ "id": id, "object": "model", "owned_by": "lazyllama" }))
        .collect();
    Json(serde_json::json!({ "object": "list", "data": data }))
}

impl ControlApi {
    /// The availability of every profile now (REQ-PROF-010, REQ-CFG-006/AC2): a model file can
    /// appear or vanish while the daemon runs, so it is read per request, not once at start.
    pub(super) async fn profile_checks(
        &self,
    ) -> std::collections::BTreeMap<String, crate::config::Check> {
        let targets: Vec<(String, std::path::PathBuf, Option<std::path::PathBuf>, bool)> = self
            .profiles
            .iter()
            .map(|(id, m)| {
                (
                    id.clone(),
                    m.model.clone().into(),
                    m.server.clone(),
                    m.files_authoritative,
                )
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            targets
                .into_iter()
                .map(|(id, model, server, authoritative)| {
                    let check = if authoritative {
                        crate::config::profile_check(&model, server.as_deref())
                    } else {
                        Ok(()) // not measured: an external router owns the model files
                    };
                    (id, check)
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    /// `/v1/status.unavailable`: each profile that cannot be used, with the code and the reason
    /// (REQ-PRX-015/AC2).
    pub(super) async fn unavailable(&self) -> Vec<serde_json::Value> {
        self.profile_checks()
            .await
            .into_iter()
            .filter_map(|(id, c)| {
                c.err()
                    .map(|u| serde_json::json!({ "id": id, "code": u.code, "reason": u.reason }))
            })
            .collect()
    }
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
    let body =
        match read_body_limited(body, content_length(&headers), api.limits.max_body_bytes).await {
            Ok(b) => b,
            Err(e) => return e.request_id(&rid).into_response(),
        };
    // Only the model id is read from the body; the original bytes are what gets forwarded.
    let model = match validate_chat_body(&body) {
        Ok(v) => v.model,
        Err(e) => return e.request_id(&rid).into_response(),
    };

    // A profile with `serve = false` is not offered to clients (REQ-PROF-007/AC1).
    if api.profiles.get(&model).is_some_and(|m| !m.serve) {
        return ApiError::new(
            ErrorCode::ModelNotFound,
            format!("unknown model '{model}': the profile is not served (serve = false)"),
        )
        .request_id(&rid)
        .into_response();
    }

    // make it resident before forwarding. Idempotent: AlreadyResident is the fast path.
    match api
        .ensure(
            EnsureRequest {
                profile: model.clone(),
                ..Default::default()
            },
            &ProgressSink::None,
        )
        .await
    {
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
        EnsureOutcome::Loaded { .. } | EnsureOutcome::AlreadyResident { .. } => {}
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
