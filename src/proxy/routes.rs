//! Route table, auth/request-id layers and the listener (extracted from `control_api` in T2.3).
//! Spawn from the start-up code: `tokio::spawn(proxy::serve(api, addr));`
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Extension, State},
    http::StatusCode,
    response::IntoResponse,
    response::sse::{Event as SseEvent, KeepAlive, Sse},
    routing::{MethodRouter, get, post},
};
use tokio::sync::mpsc;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};

use super::ControlApi;
use super::body_idle;
use super::ensure::{EnsureOutcome, EnsureRequest, EnsureResponse, ProgressSink, Stage};
use super::envelope::{EnvelopeJson, EnvelopeQuery, oracle_rejected};
use super::health::{h_health, h_status};
use super::helper_routes::{h_embeddings, h_rerank};
use super::openai::{h_chat, h_models, h_not_supported};
use super::refused_body;
use super::streaming::{self, RequestId};
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;

async fn h_ensure(
    State(api): State<Arc<ControlApi>>,
    Extension(rid): Extension<RequestId>,
    EnvelopeJson(req): EnvelopeJson<EnsureRequest>,
) -> axum::response::Response {
    let rid = rid.0;
    let profile = req.profile.clone();
    if let Some(e) = api.refuse_unserved(&profile) {
        return e.request_id(&rid).into_response();
    }
    match api.ensure(req, &ProgressSink::None).await {
        EnsureOutcome::Loaded {
            model,
            endpoint,
            load_ms,
            vram_estimate_gb,
        } => (
            StatusCode::OK,
            Json(EnsureResponse {
                status: "loaded".into(),
                model,
                endpoint,
                load_ms: Some(load_ms),
                vram_estimate_gb,
                detail: None,
            }),
        )
            .into_response(),
        EnsureOutcome::AlreadyResident { model, endpoint } => (
            StatusCode::OK,
            Json(EnsureResponse {
                status: "already_resident".into(),
                model,
                endpoint,
                load_ms: None,
                vram_estimate_gb: None,
                detail: None,
            }),
        )
            .into_response(),
        EnsureOutcome::Oom(i) => oracle_rejected(
            format!(
                "need ~{:.1}GB VRAM (have {:.1}) / ~{:.1}GB RAM (have {:.1})",
                i.need_vram_gb, i.total_vram_gb, i.need_ram_gb, i.total_ram_gb
            ),
            &i,
        )
        .request_id(&rid)
        .into_response(),
        EnsureOutcome::Bad(e) => ApiError::new(
            ErrorCode::ModelNotFound,
            format!("unknown model '{profile}': {e}"),
        )
        .request_id(&rid)
        .into_response(),
        EnsureOutcome::Refused(e) => e.request_id(&rid).into_response(),
        EnsureOutcome::Err(e) => {
            ApiError::new(ErrorCode::RuntimeStartFailed, format!("load failed: {e}"))
                .request_id(&rid)
                .into_response()
        }
    }
}

async fn h_ensure_stream(
    State(api): State<Arc<ControlApi>>,
    Extension(rid): Extension<RequestId>,
    EnvelopeQuery(req): EnvelopeQuery<EnsureRequest>,
) -> axum::response::Response {
    if let Some(e) = api.refuse_unserved(&req.profile) {
        return e.request_id(rid.0).into_response();
    }
    let (ptx, prx) = mpsc::channel::<Stage>(16);
    let a = api.clone();
    tokio::spawn(async move {
        let outcome = a.ensure(req, &ProgressSink::Chan(ptx.clone())).await;
        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = ptx.send(Stage::from_outcome(outcome)).await; // terminal frame
    });
    let stream = ReceiverStream::new(prx).map(|s| SseEvent::default().json_data(&s));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Every path `router()` can serve. Must equal the policy's path set (REQ-SEC-001/AC3).
pub const HANDLER_PATHS: &[&str] = &[
    "/healthz",
    "/v1/models",
    "/v1/status",
    "/v1/chat/completions",
    "/v1/embeddings",
    "/v1/rerank",
    "/v1/ensure",
    "/v1/ensure/stream",
];

fn handler_for(path: &str) -> Option<MethodRouter<Arc<ControlApi>>> {
    Some(match path {
        "/healthz" => get(h_health),
        "/v1/models" => get(h_models),
        "/v1/status" => get(h_status),
        "/v1/chat/completions" => post(h_chat),
        "/v1/embeddings" => post(h_embeddings),
        "/v1/rerank" => post(h_rerank),
        "/v1/ensure" => post(h_ensure),
        "/v1/ensure/stream" => get(h_ensure_stream),
        _ => return None,
    })
}

/// The router: one route per policy row, the auth layer over everything, default-deny fallback.
/// `admin` holds the daemon's `/admin/*` routes; without it, admin paths are not registered.
pub fn router(api: Arc<ControlApi>, auth: Arc<crate::auth::AuthState>) -> Result<Router, String> {
    router_with_admin(api, auth, None)
}

pub fn router_with_admin(
    api: Arc<ControlApi>,
    auth: Arc<crate::auth::AuthState>,
    admin: Option<Router>,
) -> Result<Router, String> {
    let mut r = Router::new();
    for p in crate::auth::POLICY {
        let h =
            handler_for(p.path).ok_or_else(|| format!("policy entry {} has no handler", p.path))?;
        r = r.route(p.path, h);
    }
    let body_idle = api.body_idle;
    let mut r = r.fallback(h_not_supported).with_state(api);
    if let Some(admin) = admin {
        r = r.merge(admin);
    }
    // inside the auth layer: only the body of an accepted request is read on
    // the idle limit is inside the refusal drain, which reads with bounds of its own
    Ok(r.layer(axum::middleware::from_fn_with_state(
        body_idle,
        body_idle::middleware,
    ))
    .layer(axum::middleware::from_fn(refused_body::middleware))
    .layer(axum::middleware::from_fn_with_state(
        auth,
        crate::auth::middleware,
    ))
    // Outermost (added last): the id exists before auth runs, so every envelope carries it.
    .layer(axum::middleware::from_fn(streaming::request_id_middleware)))
}

/// The full app (auth, request ids, routes) over `api`, logging auth decisions to its event channel.
pub fn app(api: Arc<ControlApi>) -> Result<Router, String> {
    let log_tx = api.tx.clone();
    let auth = crate::auth::AuthState::with_keys(
        api.control_token.clone(),
        None,
        api.keys.clone(),
        api.allow_query_token,
        move |line| {
            // ignored: a full or closed log channel drops the line; logging must never block or fail the caller
            let _ = log_tx.try_send(Event::LogLine(line));
        },
    );
    router(api, auth)
}

/// The daemon's app: `app` plus the admin routes, guarded by the admin token or a UDS peer.
pub fn app_with_admin(
    api: Arc<ControlApi>,
    admin: Router,
    admin_token: String,
) -> Result<Router, String> {
    let log_tx = api.tx.clone();
    let auth = crate::auth::AuthState::with_keys(
        api.control_token.clone(),
        Some(admin_token),
        api.keys.clone(),
        api.allow_query_token,
        move |line| {
            // ignored: a full or closed log channel drops the line; logging must never block or fail the caller
            let _ = log_tx.try_send(Event::LogLine(line));
        },
    );
    router_with_admin(api, auth, Some(admin))
}

/// Spawn from the v0.2 start-up: `tokio::spawn(control_api::serve(api, addr));`
pub async fn serve(api: Arc<ControlApi>, addr: std::net::SocketAddr) {
    let api_tx = api.tx.clone();
    let app = match app(api) {
        Ok(a) => a,
        Err(e) => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = api_tx
                .send(Event::Error {
                    source: "control_api".into(),
                    message: format!("cannot build router: {e}"),
                })
                .await;
            return;
        }
    };
    match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => {
            // ignored: serve ends only when the listener fails or the process exits; v0.2.0 discarded it too (behavior preserved)
            let _ = axum::serve(
                l,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        }
        Err(e) => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = api_tx
                .send(Event::Error {
                    source: "control_api".into(),
                    message: format!("bind {addr} failed: {e}"),
                })
                .await;
        }
    }
}
