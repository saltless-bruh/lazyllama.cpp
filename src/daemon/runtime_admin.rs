//! Admin routes for runtimes and profiles (REQ-CLI-001): `runtime list|use`, `profile show|
//! apply` (`show|derive-baseline` are in `profile_admin`), and the request counts a client shows before it asks for a change
//! that interrupts or delays requests (REQ-TUI-013). Changes are managed mode only: an
//! external runtime belongs to systemd, so there `runtime list` only reports (design 6.5).
mod channels;
mod tuner;
mod tuner_check;
mod tuner_view;

use super::admin::AdminCtx;
use crate::config::RuntimeDef;
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;
use crate::runtime::capability::CapabilitySet;
use crate::runtime::external::{External, configured, report};
use crate::runtime::facts::RuntimeFacts;
use crate::runtime::fingerprint::Fingerprint;
use crate::runtime::instances::Instances;
use crate::runtime::pinned::Pinned;
use crate::runtime::switch::{SwitchError, SwitchReport, execute_then};
use crate::runtime::switch_target::{Prepared, prepare_profile, prepare_runtime};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// Tie the control API to the managed runtime: readiness, the daemon's own models, and one
/// ensure lock and request counter for the proxy and for switches (DEC-03, REQ-RT-010/AC1).
pub(super) fn bind_runtime(
    mut api: crate::proxy::ControlApi,
    rt: &crate::runtime::Runtime,
    reload: &super::reload::ReloadCtx,
) -> crate::proxy::ControlApi {
    if let Some(rx) = rt.ready_rx() {
        api = api.upstream_ready(rx);
    }
    if let Some(l) = rt.loaded_models() {
        api = api.loaded_models(l);
    }
    if let Some(e) = rt.external_probe() {
        reload.attach_external(e);
    }
    if let Some(i) = rt.instances() {
        reload.attach_instances(i.clone());
        api = api
            .gate(i.ensure_lock(), i.in_flight())
            .operator_stops(i.stop_signal())
            .instance_ends(i.ends_signal());
    }
    api
}

pub fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/runtimes", get(list))
        .route("/admin/requests", get(requests))
        .route("/admin/runtime/use", post(use_runtime))
        .route("/admin/profile/apply", post(apply))
        .merge(super::profile_admin::routes())
        .merge(channels::routes())
        .merge(tuner::routes())
        .merge(tuner_view::routes())
}

#[derive(Debug, Deserialize)]
struct UseBody {
    runtime: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
struct ApplyBody {
    profile: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    dry_run: bool,
}

/// The instances of a managed daemon; external mode has none. A reload gives them the config.
pub(super) async fn managed(ctx: &AdminCtx) -> Result<Arc<Instances>, ApiError> {
    let i = ctx
        .runtime
        .as_ref()
        .and_then(|r| r.instances())
        .ok_or_else(|| {
            ApiError::new(
                ErrorCode::EndpointNotSupported,
                "unavailable: external mode (systemd owns the runtime; use `service` commands)",
            )
        })?;
    Ok(i)
}

pub(super) fn api_error(e: SwitchError) -> ApiError {
    match e {
        SwitchError::UnknownRuntime(r) => {
            ApiError::new(ErrorCode::RuntimeNotFound, format!("unknown runtime {r:?}"))
        }
        SwitchError::UnknownProfile(p) => {
            ApiError::new(ErrorCode::ModelNotFound, format!("unknown profile {p:?}"))
        }
        SwitchError::Capability(c) => {
            let code = if c.code == crate::runtime::validate::CONFIG_INVALID {
                ErrorCode::ConfigInvalid
            } else {
                ErrorCode::RuntimeCapabilityMissing
            };
            ApiError::new(code, c.reasons.join("; ")).details(json!({ "params": c.params }))
        }
        SwitchError::Resolve(e) => ApiError::new(ErrorCode::ConfigInvalid, e.to_string()),
        e @ SwitchError::OperatorPreset => ApiError::new(ErrorCode::ConfigInvalid, e.to_string()),
        e @ (SwitchError::Stopped
        | SwitchError::Refused(_)
        | SwitchError::Failed(_)
        | SwitchError::Load(_)) => ApiError::new(ErrorCode::RuntimeStartFailed, e.to_string()),
    }
}

/// `GET /admin/requests`: the main-runtime requests streaming and waiting now.
async fn requests(State(ctx): State<Arc<AdminCtx>>) -> Response {
    // The proxy counts in both modes; without a control API the instances' counter is read.
    if let Some(api) = &ctx.api {
        return Json(api.request_counts()).into_response();
    }
    match managed(&ctx).await {
        Ok(i) => Json(i.in_flight().counts()).into_response(),
        Err(e) => e.into_response(),
    }
}

fn fingerprint_json(f: &Fingerprint, caps: &CapabilitySet) -> Value {
    json!({
        "commit": f.commit.value,
        "commit_source": f.commit.source,
        "branch": f.branch.value,
        "branch_source": f.branch.source,
        "binary_sha256": f.server_sha256.value,
        "binary_sha256_source": f.server_sha256.source,
        "build": caps.build(),
        "build_source": caps.build().map_or(
            "the --version text has no version line of a known form",
            |_| "the version line of --version",
        ),
        "cuda_version": f.cuda_version.value,
        "cuda_source": f.cuda_version.source,
    })
}

/// `GET /admin/runtimes`: each configured runtime with its probed capabilities and its
/// fingerprint. A value that was not measured is `null` with its reason (INV-18).
async fn list(State(ctx): State<Arc<AdminCtx>>) -> Response {
    if let Some(external) = ctx.runtime.as_ref().and_then(|r| r.external_probe()) {
        let mut v = list_external(&external).await;
        v["health"] = json!(health(&ctx));
        return Json(v).into_response();
    }
    let i = match managed(&ctx).await {
        Ok(i) => i,
        Err(e) => return e.into_response(),
    };
    let cfg = i.config();
    let active = i.current_unit().await.map(|u| u.runtime);
    let mut rows = Vec::new();
    for (id, def) in &cfg.runtimes {
        let is_active = json!(active.as_deref() == Some(id.as_str()));
        let facts = i.runtime_facts(id).await.map_err(|e| e.to_string());
        let mut entry = row(id, def, is_active, facts.clone());
        if let Some(live) = i.live(id) {
            entry["running_build"] = running_build(&live, def, facts.ok().as_ref());
        }
        rows.push(entry);
    }
    let health = health(&ctx);
    Json(json!({ "runtimes": rows, "active": active, "health": health })).into_response()
}

/// The last health probe of the running runtime; `None` before the first one.
fn health(ctx: &AdminCtx) -> Option<String> {
    ctx.shared
        .runtime_health
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn row(id: &str, def: &RuntimeDef, active: Value, facts: Result<RuntimeFacts, String>) -> Value {
    let mut row = json!({
        "id": id,
        "type": def.kind,
        "server": def.server,
        "active": active,
    });
    match facts {
        Ok(f) => {
            row["available"] = json!(true);
            row["reason"] = Value::Null;
            row["fingerprint"] = fingerprint_json(&f.fingerprint, &f.caps);
            row["capabilities"] = serde_json::to_value(&f.caps)
                .map(|v| v["capabilities"].clone())
                .unwrap_or(Value::Null);
        }
        Err(why) => {
            row["available"] = json!(false);
            row["reason"] = json!(why);
            row["fingerprint"] = Value::Null;
            row["capabilities"] = json!({});
        }
    }
    row
}

/// The build of the live process, beside the configured file that the row describes
/// (REQ-RT-006/AC2).
fn running_build(live: &Pinned, def: &RuntimeDef, configured: Option<&RuntimeFacts>) -> Value {
    let f = live.fingerprint.as_ref();
    json!({
        "server": live.executable,
        "binary_sha256": f.and_then(|f| f.server_sha256.value.clone()),
        "commit": f.and_then(|f| f.commit.value.clone()),
        "binary_sha256_source": f.map_or_else(
            || "the running build was not fingerprinted".to_string(),
            |f| f.server_sha256.source.to_string(),
        ),
        "commit_source": f.map_or_else(
            || "the running build was not fingerprinted".to_string(),
            |f| f.commit.source.to_string(),
        ),
        "differs_from_configured":
            live.differs(&def.server, configured.map(|c| &c.fingerprint)),
    })
}

/// External mode: a read-only report of the configured files. What the unit runs is not
/// known, so no runtime is `active` (REQ-RT-019/AC1, AC2).
async fn list_external(external: &External) -> Value {
    let cfg = external.config();
    let mut rows = Vec::new();
    for (id, def) in &cfg.runtimes {
        rows.push(row(id, def, Value::Null, external.facts(id).await));
    }
    let mut v = json!({
        "mode": "external",
        "runtimes": rows,
        "active": null,
        "note": external.note(),
        "unavailable_features": report(&cfg).unavailable_features,
    });
    if let Err(why) = configured(&cfg) {
        v["fingerprint"] = Value::Null;
        v["capabilities"] = Value::Null;
        v["reason"] = json!(why);
    }
    v
}

fn merge(mut a: Value, b: &Value) -> Value {
    if let (Some(x), Some(y)) = (a.as_object_mut(), b.as_object()) {
        x.extend(y.clone());
    }
    a
}

fn report_json(r: &SwitchReport, extra: Value) -> Value {
    let mut v = json!({
        "change": r.change,
        "statement": r.change.statement(),
        "runtime": r.runtime,
        "profile": r.profile,
        "pid_before": r.pid_before,
        "pid_after": r.pid_after,
        "active_at_start": r.active_at_start,
        "cancelled": r.cancelled,
    });
    if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
        a.extend(b.clone());
    }
    v
}

/// Run a prepared switch, or only describe it (`dry_run`), and log what happened.
async fn run(
    ctx: &AdminCtx,
    i: &Arc<Instances>,
    p: &Prepared,
    how: (bool, bool),
    extra: Value,
) -> Response {
    let (force, dry) = how;
    if dry {
        let pid = i.main_pid().await;
        let r = SwitchReport {
            change: p.change,
            runtime: p.target.unit.runtime.clone(),
            profile: p.target.unit.profile.clone(),
            pid_before: pid,
            pid_after: None,
            active_at_start: i.in_flight().active(),
            cancelled: 0,
        };
        return Json(report_json(&r, merge(json!({ "dry_run": true }), &extra))).into_response();
    }
    ctx.shared.log(format!(
        ">>> SWITCH: {} (runtime {}{})",
        p.change.statement(),
        p.target.unit.runtime,
        p.target
            .unit
            .profile
            .as_deref()
            .map_or(String::new(), |id| format!(", profile {id}"))
    ));
    let (tx, shared) = (ctx.events_tx.clone(), ctx.shared.clone());
    let loads = p.target.load.as_ref().map(|(id, _)| id.clone());
    // runs with the change, also when the client has gone by then
    let after = move |error: Option<String>| async move {
        if let Some(e) = error {
            shared.log(format!(">>> SWITCH ERROR: {e}"));
        } else if let Some(id) = loads {
            // ignored: the hub owns the receiver for the daemon's lifetime
            let _ = tx.send(Event::ActiveModelSet(id)).await;
        }
    };
    match execute_then(i, p, force, after).await {
        Ok(r) => {
            let own = json!({ "dry_run": false, "forced": force });
            Json(report_json(&r, merge(own, &extra))).into_response()
        }
        Err(e) => api_error(e).into_response(),
    }
}

/// `POST /admin/runtime/use` (REQ-RT-010/AC1).
async fn use_runtime(State(ctx): State<Arc<AdminCtx>>, Json(b): Json<UseBody>) -> Response {
    let i = match managed(&ctx).await {
        Ok(i) => i,
        Err(e) => return e.into_response(),
    };
    match prepare_runtime(&i, &b.runtime).await {
        Ok(p) => run(&ctx, &i, &p, (b.force, b.dry_run), json!({})).await,
        Err(e) => api_error(e).into_response(),
    }
}

/// `POST /admin/profile/apply` (REQ-PROF-005/AC1): validate, consult the oracle, then switch.
async fn apply(State(ctx): State<Arc<AdminCtx>>, Json(b): Json<ApplyBody>) -> Response {
    let i = match managed(&ctx).await {
        Ok(i) => i,
        Err(e) => return e.into_response(),
    };
    let p = match prepare_profile(&i, &b.profile).await {
        Ok(p) => p,
        Err(e) => return api_error(e).into_response(),
    };
    let verdict = match &ctx.api {
        Some(api) => api.consult_oracle(&b.profile).await,
        None => None,
    };
    if let Some(v) = verdict.as_ref().filter(|v| !v.ok) {
        return ApiError::new(
            ErrorCode::OracleRejected,
            format!(
                "'{}' needs ~{:.1} GB VRAM (have {:.1}) / ~{:.1} GB RAM (have {:.1}); refusing to apply (would OOM)",
                b.profile, v.need_vram_gb, v.total_vram_gb, v.need_ram_gb, v.total_ram_gb
            ),
        )
        .details(json!({ "oracle": v }))
        .into_response();
    }
    let oracle = json!({
        "oracle": verdict,
        "oracle_note": verdict.is_none().then_some(
            "not measured: the profile is not in the control API's table"
        ),
    });
    run(&ctx, &i, &p, (b.force, b.dry_run), oracle).await
}
