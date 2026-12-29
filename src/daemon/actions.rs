//! Admin routes that act on the host: today's TUI actions, moved into the daemon with the
//! same behavior (process signals, hot-swap, crash dump). Results arrive as log
//! lines on the event stream, as they did in the TUI's log pane.
use super::admin::AdminCtx;
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;
use crate::process::{self, ProcessInfo};
use crate::proxy::UpstreamState;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::get, routing::post};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// The process a client pointed at: enough to re-check identity before any signal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessRef {
    pub name: String,
    pub start_time_ticks: u64,
    pub uid: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HotSwap {
    pub model: String,
    /// Send the router its own key on the direct call (external mode, loopback only); managed
    /// mode always does.
    pub use_key: bool,
    /// Of the screen that confirmed the reload (CR-24).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_mark: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrashDump {
    pub timestamp: String,
    pub content: String,
}

/// What the daemon knows about the upstream router, for the moved actions.
#[derive(Debug, Clone)]
pub struct Upstream {
    pub host: String,
    pub port: u16,
    pub infer_bearer: Option<String>,
    pub managed: bool,
    pub service_name: String,
    /// The operator's own preset of a v1 config; no action writes it.
    pub router_ini: Option<String>,
}

pub fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/processes", get(processes))
        .route("/admin/processes/{pid}/{verb}", post(signal))
        .route("/admin/hotswap", post(hot_swap))
        .route("/admin/crash-dump", post(crash_dump))
}

fn accepted() -> Response {
    Json(serde_json::json!({ "accepted": true })).into_response()
}

fn log(ctx: &AdminCtx, line: String) {
    ctx.shared.log(line);
}

/// `GET /admin/processes`: the latest poll's process table (GPU memory merged in).
async fn processes(State(ctx): State<Arc<AdminCtx>>) -> Json<Vec<ProcessInfo>> {
    let hw = ctx
        .shared
        .hw
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    Json(hw.map(|h| h.processes).unwrap_or_default())
}

/// `POST /admin/processes/{pid}/{term|kill}`: identity re-checked, exact PID (INV-09).
async fn signal(
    State(ctx): State<Arc<AdminCtx>>,
    Path((pid, verb)): Path<(u32, String)>,
    Json(r): Json<ProcessRef>,
) -> Response {
    let info = ProcessInfo {
        pid,
        name: r.name,
        memory_bytes: 0,
        gpu_memory_bytes: None,
        gpu_memory_reason: None,
        command: None,
        start_time_ticks: r.start_time_ticks,
        uid: r.uid,
    };
    let svc = ctx.upstream.service_name.clone();
    let grace_ms = ctx.settings.term_grace_ms;
    let helpers = ctx.shared.helpers.pids();
    let kill = match verb.as_str() {
        "term" => false,
        "kill" => true,
        other => {
            return crate::error::ApiError::new(
                crate::error::ErrorCode::EndpointNotSupported,
                format!("/admin/processes/{pid}/{other} is not supported"),
            )
            .into_response();
        }
    };
    log(
        &ctx,
        format!(
            ">>> PROCESS: {} {pid} ({}) requested",
            if kill { "SIGKILL" } else { "SIGTERM" },
            info.name
        ),
    );
    let line = tokio::task::spawn_blocking(move || {
        let target = process::Target::select(&info);
        // the unit's tree (external mode) and the daemon's own: managed runtime and helpers
        let mut protected = process::runtime_tree(&svc);
        protected.extend(process::own_descendants());
        let mut guard = process::Guard::current(protected);
        for (id, pid) in helpers {
            let tree = process::tree_of(pid).into_iter();
            guard.helper_pids.extend(tree.map(|p| (p, id.clone())));
        }
        if kill {
            process::describe_kill(&target, &process::kill_guarded(&target, &guard))
        } else {
            let r = process::terminate_guarded(&target, &guard, Duration::from_millis(grace_ms));
            process::describe_terminate(&target, &r, grace_ms)
        }
    })
    .await
    .unwrap_or_else(|e| format!(">>> PROCESS: signal task failed: {e}"));
    log(&ctx, line.clone());
    Json(serde_json::json!({ "accepted": true, "result": line })).into_response()
}

/// With no router there is nothing to swap: the server would answer for `model` with the one
/// it holds. Nothing is sent, and the log says which it is.
async fn refused_without_router(ctx: &AdminCtx, model: &str) -> bool {
    let Some(i) = ctx.runtime.as_ref().and_then(|r| r.instances()) else {
        return false;
    };
    let Some(runs) = i.single_model().await else {
        return false;
    };
    if runs == model {
        log(
            ctx,
            format!(">>> HOT-SWAP: [{model}] is the model of this process."),
        );
    } else {
        let message = format!(
            "the runtime has no router and serves {runs}: run `lazyllama profile apply {model}`"
        );
        log(ctx, format!(">>> HOT-SWAP: refused: {message}"));
        // ignored: the hub owns the receiver for the daemon's lifetime
        let _ = ctx
            .events_tx
            .send(Event::Error {
                source: "hot-swap".into(),
                message,
            })
            .await;
    }
    true
}

/// `POST /admin/hotswap`: today's hot-swap, unchanged (BD-19 stays until P6).
async fn hot_swap(State(ctx): State<Arc<AdminCtx>>, Json(h): Json<HotSwap>) -> Response {
    let u = &ctx.upstream;
    let instances = ctx.runtime.as_ref().and_then(|r| r.instances());
    if instances.is_some_and(|i| !i.unstopped_since(h.stop_mark.as_deref())) {
        let why = crate::runtime::stop_mark::STOPPED_MEANWHILE;
        return ApiError::new(ErrorCode::ProcessChanged, why).into_response();
    }
    log(
        &ctx,
        format!(">>> HOT-SWAP: Requesting [{}] from router...", h.model),
    );
    let bearer = if u.managed {
        u.infer_bearer.clone()
    } else {
        crate::model::hotswap::direct_router_bearer(&u.host, h.use_key, u.infer_bearer.as_deref())
    };
    if refused_without_router(&ctx, &h.model).await {
        return accepted();
    }
    let ready = ctx.runtime.as_ref().and_then(|r| r.ready_rx());
    if ready
        .as_ref()
        .is_some_and(|rx| *rx.borrow() != UpstreamState::Up)
    {
        log(
            &ctx,
            ">>> HOT-SWAP: the runtime is not running; nothing was sent".into(),
        );
        return accepted();
    }
    let (host, port, tx) = (u.host.clone(), u.port, ctx.events_tx.clone());
    let gate = match ctx.runtime.as_ref().and_then(|r| r.instances()) {
        Some(i) => i.load_gate().await,
        None => Default::default(), // external: always open, no PID known
    };
    // The model is the daemon's own from the start of the load (REQ-RT-022/AC3).
    let loaded = ctx.runtime.as_ref().and_then(|r| r.loaded_models());
    let resident = ctx.shared.resident.clone();
    let epoch = resident.epoch();
    let api = ctx.api.clone();
    tokio::spawn(async move {
        let result = crate::model::hotswap::warm_load_registered(
            &host,
            port,
            bearer,
            &h.model,
            loaded.as_ref(),
            gate,
        )
        .await;
        let ev = match result {
            Ok(()) => {
                resident.loaded(epoch, &h.model);
                Event::LogLine(format!(">>> HOT-SWAP: [{}] resident & warm.", h.model))
            }
            Err(message) => {
                if let Some(api) = &api {
                    resident.keep_if_listed(&api.router_ready().await);
                }
                Event::Error {
                    source: "hot-swap".into(),
                    message,
                }
            }
        };
        // ignored: the hub owns the receiver for the daemon's lifetime
        let _ = tx.send(ev).await;
    });
    accepted()
}

/// `POST /admin/crash-dump`: written by the daemon under its data dir.
async fn crash_dump(State(ctx): State<Arc<AdminCtx>>, Json(c): Json<CrashDump>) -> Response {
    let cfg = match &ctx.reload {
        Some(r) => r.config().await,
        None => Default::default(),
    };
    let stamp: String = c
        .timestamp
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    let env = |k: &str| std::env::var(k).ok();
    let path = crate::storage::crash_dump::path(&cfg, &env, &stamp)
        .display()
        .to_string();
    log(&ctx, format!(">>> CRASH DUMP -> {path}"));
    let (rt, tx) = (ctx.runtime.clone(), ctx.events_tx.clone());
    // in the task: external mode may have to probe the configured binary first
    tokio::spawn(async move {
        let fingerprint = match rt {
            Some(rt) => rt.fingerprint().await,
            None => Err("no runtime in this daemon".to_string()),
        };
        let content = crate::storage::crash_dump::with_fingerprint(c.content, fingerprint);
        crate::storage::crash_dump::write_crash_dump(path, content, tx).await;
    });
    accepted()
}
