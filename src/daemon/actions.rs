//! Admin routes that act on the host: today's TUI actions, moved into the daemon with the
//! same behavior (process signals, tuner apply, hot-swap, crash dump). Results arrive as log
//! lines on the event stream, as they did in the TUI's log pane.
use super::admin::AdminCtx;
use crate::events::Event;
use crate::process::{self, ProcessInfo};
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
pub struct TunerApply {
    pub section: String,
    pub kv: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HotSwap {
    pub model: String,
    /// The tuner's "use the router key" toggle (external mode); managed mode always uses it.
    pub use_key: bool,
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
    pub router_ini: Option<String>,
}

pub fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/processes", get(processes))
        .route("/admin/processes/{pid}/{verb}", post(signal))
        .route("/admin/tuner/apply", post(tuner_apply))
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
        let guard = process::Guard::current(process::runtime_tree(&svc));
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

/// `POST /admin/tuner/apply`: write the preset section, then restart the runtime through its
/// owner (managed: the daemon's child; external: the unit).
async fn tuner_apply(State(ctx): State<Arc<AdminCtx>>, Json(t): Json<TunerApply>) -> Response {
    log(
        &ctx,
        format!(
            ">>> TUNER: writing {} keys to [{}] in router.ini...",
            t.kv.len(),
            t.section
        ),
    );
    let ini = std::path::PathBuf::from(ctx.upstream.router_ini.clone().unwrap_or_default());
    if ctx.upstream.managed {
        let path = ini.to_string_lossy().to_string();
        match crate::storage::router_ini::upsert_file(&path, &t.section, &t.kv).await {
            crate::storage::router_ini::Upsert::Written => {
                log(
                    &ctx,
                    format!(
                        ">>> TUNER: [{}] updated. Restarting the runtime...",
                        t.section
                    ),
                );
                if let Some(rt) = &ctx.runtime {
                    let (rt, shared) = (rt.clone(), ctx.shared.clone());
                    tokio::spawn(async move {
                        if let Err(e) = rt.restart().await {
                            shared.log(format!(">>> TUNER ERROR: runtime restart failed: {e}"));
                        }
                    });
                }
            }
            crate::storage::router_ini::Upsert::SectionMissing => log(
                &ctx,
                format!(
                    ">>> TUNER ERROR: section [{}] not found in router.ini",
                    t.section
                ),
            ),
            crate::storage::router_ini::Upsert::ReadFailed => {
                log(&ctx, format!(">>> TUNER ERROR: cannot read {path}"))
            }
            crate::storage::router_ini::Upsert::WriteFailed => {
                log(&ctx, format!(">>> TUNER ERROR: cannot write {path}"))
            }
        }
        return accepted();
    }
    let tx = ctx.events_tx.clone();
    let svc = ctx.upstream.service_name.clone();
    tokio::spawn(crate::service::tuner_apply::apply(
        ini, t.section, t.kv, svc, tx,
    ));
    accepted()
}

/// `POST /admin/hotswap`: today's hot-swap, unchanged (BD-19 stays until P6).
async fn hot_swap(State(ctx): State<Arc<AdminCtx>>, Json(h): Json<HotSwap>) -> Response {
    let u = &ctx.upstream;
    log(
        &ctx,
        format!(">>> HOT-SWAP: Requesting [{}] from router...", h.model),
    );
    let bearer = if u.managed {
        u.infer_bearer.clone()
    } else {
        crate::model::hotswap::direct_router_bearer(&u.host, h.use_key, u.infer_bearer.as_deref())
    };
    let (host, port, tx) = (u.host.clone(), u.port, ctx.events_tx.clone());
    // The model is the daemon's own from the start of the load (REQ-RT-022/AC3).
    let loaded = ctx.runtime.as_ref().and_then(|r| r.loaded_models());
    tokio::spawn(async move {
        let result = crate::model::hotswap::warm_load_registered(
            &host,
            port,
            bearer,
            &h.model,
            loaded.as_ref(),
        )
        .await;
        let ev = match result {
            Ok(()) => {
                // ignored: the hub owns the receiver for the daemon's lifetime
                let _ = tx.send(Event::ActiveModelSet(h.model.clone())).await;
                Event::LogLine(format!(">>> HOT-SWAP: [{}] resident & warm.", h.model))
            }
            Err(message) => Event::Error {
                source: "hot-swap".into(),
                message,
            },
        };
        // ignored: the hub owns the receiver for the daemon's lifetime
        let _ = tx.send(ev).await;
    });
    accepted()
}

/// `POST /admin/crash-dump`: written by the daemon under its `$HOME`.
async fn crash_dump(State(ctx): State<Arc<AdminCtx>>, Json(c): Json<CrashDump>) -> Response {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let stamp: String = c
        .timestamp
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect();
    let path = format!("{home}/lazyllama_crash_{stamp}.txt");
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
