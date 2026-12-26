//! The tuner's admin routes (REQ-TUI-004, REQ-CFG-012): `GET /admin/tuner` (the controls of one
//! profile), `POST /admin/profile/{id}/params` (check, write, then apply) and
//! `GET /admin/models` (F3). The daemon decides what can be changed; a client only asks.
use super::super::admin::AdminCtx;
use super::super::profile_admin::source_facts;
use super::super::reload::{self, ReloadCtx};
use super::{api_error, managed};
use crate::config::param_write::{self, Changes, Edit, ParamWriteError};
use crate::config::{ConfigV2, Profile};
use crate::error::{ApiError, ErrorCode};
use crate::events::Event;
use crate::model::controls::{CONTROLS, Control};
use crate::model::params::{self, Kind, Scope};
use crate::model::views::{ControlView, ModelRow, TunerView, ValueKind};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::edit_apply::NextLoad;
use crate::runtime::instances::Instances;
use crate::runtime::switch::{Change, execute};
use crate::runtime::switch_target::prepare_profile;
use crate::runtime::validate::{self, ServeMode};
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

pub(super) fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/tuner", get(view))
        .route("/admin/models", get(models))
        .route("/admin/profile/{id}/params", post(params_route))
}

/// Why nothing may be changed here. A v1 file would silently change its schema, an external
/// runtime does not take its arguments from profiles, and the operator's own `router_ini`
/// holds the model settings.
fn read_only_reason(v1: bool, external: bool, operator_ini: bool) -> Option<&'static str> {
    if v1 {
        return Some("read-only: a v1 config; run `lazyllama config migrate` first");
    }
    if external {
        return Some(
            "read-only: external mode; systemd owns the runtime and its arguments do not come \
             from profiles",
        );
    }
    operator_ini.then_some(
        "read-only: the operator's router_ini holds the model settings; run \
         `lazyllama config migrate` first",
    )
}

async fn read_only(ctx: &AdminCtx, reload: &ReloadCtx, cfg: &ConfigV2) -> Option<&'static str> {
    let path = reload.config_path();
    let v2 = tokio::fs::read_to_string(&path).await.is_ok_and(|text| {
        text.parse::<toml::Table>()
            .is_ok_and(|t| t.get("schema_version").and_then(toml::Value::as_integer) == Some(2))
    });
    let external = ctx.runtime.as_ref().and_then(|r| r.instances()).is_none();
    let operator_ini = cfg.legacy.router_ini.is_some() || ctx.upstream.router_ini.is_some();
    read_only_reason(!v2, external, operator_ini)
}

fn reloader(ctx: &AdminCtx) -> Result<Arc<ReloadCtx>, ApiError> {
    ctx.reload.clone().ok_or_else(|| {
        ApiError::new(
            ErrorCode::EndpointNotSupported,
            "this admin API has no config",
        )
    })
}

/// The capabilities profile `id` is judged by, or why they are not known.
async fn caps_of(ctx: &AdminCtx, id: &str, p: &Profile) -> Result<CapabilitySet, ApiError> {
    match ctx.runtime.as_ref().and_then(|r| r.instances()) {
        Some(i) => i.profile_caps(&p.runtime, id).await.map_err(api_error),
        None => Ok(source_facts(ctx, &p.runtime).await?.caps),
    }
}

fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Model => "model_reload",
        Scope::Process => "runtime_restart",
    }
}

/// The values a control offers, or why it offers none.
fn choices(
    kind: Kind,
    flag: Option<&str>,
    caps: &CapabilitySet,
    models: &[String],
) -> Result<Vec<String>, String> {
    match kind {
        Kind::Enum => flag
            .and_then(|f| caps.choices(f))
            .map(<[String]>::to_vec)
            .ok_or_else(|| {
                format!(
                    "the runtime's help lists no values for {}",
                    flag.unwrap_or("this setting")
                )
            }),
        Kind::Path if models.is_empty() => Err("no model file is known".into()),
        Kind::Path => Ok(models.to_vec()),
        Kind::List => Err("a list: edit in the config file".into()),
        Kind::Int { .. } | Kind::Float | Kind::Bool => Ok(Vec::new()),
    }
}

fn control_view(
    c: &Control,
    p: &Profile,
    caps: &Result<CapabilitySet, String>,
    models: &[String],
) -> Option<ControlView> {
    let spec = params::lookup(c.param)?;
    let offered = caps.as_ref().map_err(Clone::clone).and_then(|caps| {
        let flag = validate::param_support(spec, caps)?;
        choices(spec.kind, flag, caps, models)
    });
    let (kind, min, max) = match spec.kind {
        Kind::Int { min, max } => (ValueKind::Int, Some(min), Some(max)),
        Kind::Float => (ValueKind::Float, None, None),
        Kind::Bool => (ValueKind::Bool, None, None),
        Kind::Enum => (ValueKind::Enum, None, None),
        Kind::Path => (ValueKind::Path, None, None),
        Kind::List => (ValueKind::List, None, None),
    };
    Some(ControlView {
        param: c.param.to_string(),
        page: c.page,
        kind,
        step: c.step,
        min,
        max,
        scope: scope_name(spec.scope).to_string(),
        value: p
            .params
            .get(c.param)
            .and_then(|v| serde_json::to_value(v).ok()),
        enabled: offered.is_ok(),
        reason: offered.as_ref().err().cloned(),
        choices: offered.unwrap_or_default(),
    })
}

#[derive(Debug, Deserialize)]
struct ViewQuery {
    profile: Option<String>,
}

/// `GET /admin/tuner?profile=<id>`: an unknown or absent id gives the first profile.
async fn view(State(ctx): State<Arc<AdminCtx>>, Query(q): Query<ViewQuery>) -> Response {
    let reload = match reloader(&ctx) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let cfg = reload.config().await;
    let ids: Vec<String> = cfg.profiles.keys().cloned().collect();
    let id = q
        .profile
        .filter(|id| cfg.profiles.contains_key(id))
        .or_else(|| ids.first().cloned());
    let mut out = TunerView {
        profile: id.clone(),
        profiles: ids,
        runtime: None,
        read_only: read_only(&ctx, &reload, &cfg).await.map(str::to_string),
        resident: None,
        controls: Vec::new(),
    };
    if let Some((id, p)) = id.and_then(|id| cfg.profiles.get_key_value(&id)) {
        let caps = caps_of(&ctx, id, p).await.map_err(|e| e.message);
        let mut models: Vec<String> = cfg
            .profiles
            .values()
            .map(|p| p.model.display().to_string())
            .collect();
        models.sort();
        models.dedup();
        out.runtime = Some(p.runtime.clone());
        if let Some(i) = ctx.runtime.as_ref().and_then(|r| r.instances()) {
            // `None` when the router cannot be listed: not known, not "no"
            out.resident = i.holds(id).await.ok();
        }
        out.controls = CONTROLS
            .iter()
            .filter_map(|c| control_view(c, p, &caps, &models))
            .collect();
    }
    Json(out).into_response()
}

#[derive(Debug, Deserialize)]
struct ParamsBody {
    params: BTreeMap<String, Value>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    force: bool,
}

fn invalid(message: String) -> ApiError {
    ApiError::new(ErrorCode::ConfigInvalid, message)
}

/// The body's values as profile values, each checked against the registry.
fn checked(params: &BTreeMap<String, Value>) -> Result<Changes, ApiError> {
    if params.is_empty() {
        return Err(invalid("params: nothing to change".into()));
    }
    let mut out = Changes::new();
    for (name, value) in params {
        if params::lookup(name).is_none() {
            return Err(invalid(format!(
                "{name}: not in the parameter registry (Appendix D)"
            )));
        }
        let value = match value {
            Value::Null => None,
            v => {
                let v: toml::Value = serde_json::from_value(v.clone())
                    .map_err(|_| invalid(format!("{name}: not a value a profile can hold")))?;
                params::check(name, &v)
                    .map_err(|expected| invalid(format!("{name}: expected {expected}")))?;
                Some(v)
            }
        };
        out.insert(name.clone(), value);
    }
    Ok(out)
}

/// The scope of the whole change: the strongest of its params.
fn scope_of(changes: &Changes) -> Scope {
    let restarts = changes
        .keys()
        .filter_map(|n| params::lookup(n))
        .any(|s| s.scope == Scope::Process);
    if restarts {
        Scope::Process
    } else {
        Scope::Model
    }
}

fn with_changes(p: &Profile, changes: &Changes) -> Profile {
    let mut next = p.clone();
    for (name, value) in changes {
        match value {
            Some(v) => next.params.insert(name.clone(), v.clone()),
            None => next.params.remove(name),
        };
    }
    next
}

/// The oracle's refusal of `id`, as `profile apply` gives it.
async fn consult(ctx: &AdminCtx, id: &str) -> Result<Value, ApiError> {
    let verdict = match &ctx.api {
        Some(api) => api.consult_oracle(id).await,
        None => None,
    };
    match verdict {
        Some(v) if !v.ok => Err(ApiError::new(
            ErrorCode::OracleRejected,
            format!(
                "'{id}' needs ~{:.1} GB VRAM (have {:.1}) / ~{:.1} GB RAM (have {:.1}); refusing \
                 to apply (would OOM)",
                v.need_vram_gb, v.total_vram_gb, v.need_ram_gb, v.total_ram_gb
            ),
        )
        .details(json!({ "oracle": v }))),
        v => Ok(json!(v)),
    }
}

/// A change that passed every check: nothing is written yet.
struct Checked {
    edit: Edit,
    scope: Scope,
    resident: bool,
    next: ConfigV2,
    caps: CapabilitySet,
    oracle: Value,
}

async fn check_change(
    ctx: &AdminCtx,
    reload: &ReloadCtx,
    i: &Arc<Instances>,
    id: &str,
    params: &BTreeMap<String, Value>,
) -> Result<Checked, ApiError> {
    let changes = checked(params)?;
    let cfg = reload.config().await;
    let p = cfg.profiles.get(id).ok_or_else(|| {
        ApiError::new(ErrorCode::ModelNotFound, format!("unknown profile {id:?}"))
    })?;
    let profile = with_changes(p, &changes);
    let caps = i.profile_caps(&p.runtime, id).await.map_err(api_error)?;
    let mode = if caps.has("native_router") {
        ServeMode::Router
    } else {
        ServeMode::Single
    };
    validate::profile(&profile, &caps, mode).map_err(|e| api_error(e.into()))?;
    let oracle = consult(ctx, id).await?;
    let resident = i.holds(id).await.map_err(|e| {
        ApiError::new(
            ErrorCode::RuntimeStartFailed,
            format!("cannot tell what the runtime holds; nothing was written: {e}"),
        )
    })?;
    let scope = scope_of(&changes);
    let mut next = (*cfg).clone();
    next.profiles.insert(id.to_string(), profile);
    let (path, id) = (reload.config_path(), id.to_string());
    let edit = tokio::task::spawn_blocking(move || {
        param_write::plan(&path, &id, &changes, &|k| std::env::var(k).ok())
    })
    .await
    .map_err(|e| ApiError::new(ErrorCode::Internal, format!("the check ended early: {e}")))?
    .map_err(write_error)?;
    Ok(Checked {
        edit,
        scope,
        resident,
        next,
        caps,
        oracle,
    })
}

fn write_error(e: ParamWriteError) -> ApiError {
    match e {
        ParamWriteError::UnknownProfile(p) => {
            ApiError::new(ErrorCode::ModelNotFound, format!("unknown profile {p:?}"))
        }
        e => invalid(e.to_string()),
    }
}

fn next_load(id: &str) -> String {
    format!(
        "{id} is not resident: no running model changes; the values take effect at its next load"
    )
}

/// `dry_run`: what the change would do, and the requests it would wait for.
async fn preview(
    ctx: &AdminCtx,
    i: &Arc<Instances>,
    id: &str,
    c: &Checked,
) -> Result<Value, ApiError> {
    let (change, statement) = if c.resident {
        let change = i
            .change_for(&c.next, id, &c.caps)
            .await
            .map_err(api_error)?;
        (change, change.statement().to_string())
    } else {
        (Change::None, next_load(id))
    };
    let counts = match &ctx.api {
        Some(api) => api.request_counts(),
        None => i.in_flight().counts(),
    };
    Ok(json!({
        "profile": id,
        "dry_run": true,
        "written": false,
        "applied": false,
        "resident": c.resident,
        "change": change,
        "statement": statement,
        "scope": scope_name(c.scope),
        "file": c.edit.path,
        "active": counts.active,
        "queued": counts.queued,
        "oracle": c.oracle,
    }))
}

/// What happened to the running runtime after the file was written.
struct Applied {
    applied: bool,
    change: Change,
    statement: String,
    active_at_start: usize,
    cancelled: usize,
}

/// Make the written profile take effect. Runs in its own task: once the file is written, a
/// client that goes away must not leave the runtime behind it.
async fn apply(
    ctx: Arc<AdminCtx>,
    i: Arc<Instances>,
    id: String,
    force: bool,
) -> Result<Applied, ApiError> {
    let refused = |m: String| ApiError::new(ErrorCode::RuntimeStartFailed, m);
    let resident = i.holds(&id).await.map_err(refused)?
        || i.refresh_preset(&id).await.map_err(api_error)? == NextLoad::Resident;
    if !resident {
        return Ok(Applied {
            applied: false,
            change: Change::None,
            statement: next_load(&id),
            active_at_start: 0,
            cancelled: 0,
        });
    }
    let prepared = prepare_profile(&i, &id).await.map_err(api_error)?;
    let report = execute(&i, &prepared, force).await.map_err(api_error)?;
    if let Some((loaded, _)) = &prepared.target.load {
        // ignored: the hub owns the receiver for the daemon's lifetime
        let _ = ctx
            .events_tx
            .send(Event::ActiveModelSet(loaded.clone()))
            .await;
    }
    Ok(Applied {
        applied: true,
        change: report.change,
        statement: report.change.statement().to_string(),
        active_at_start: report.active_at_start,
        cancelled: report.cancelled,
    })
}

/// The file holds the new values but the runtime was not brought to them.
fn not_applied(e: ApiError, file: &std::path::Path, backup: &std::path::Path) -> ApiError {
    let reason = e.message;
    ApiError::new(
        e.code,
        format!(
            "the profile was written to {} (backup {}) but was NOT applied: {reason}",
            file.display(),
            backup.display()
        ),
    )
    .details(json!({
        "written": true,
        "applied": false,
        "reason": reason,
        "file": file,
        "backup": backup,
    }))
}

/// Write the file and reload it, then release the edit lock.
async fn write(reload: &ReloadCtx, edit: Edit) -> Result<(PathBuf, PathBuf), ApiError> {
    let file = edit.path.clone();
    let backup = tokio::task::spawn_blocking(move || edit.commit())
        .await
        .map_err(|e| ApiError::new(ErrorCode::Internal, format!("the write task failed: {e}")))?
        .map_err(write_error)?;
    reload::reload_config(reload)
        .await
        .map_err(|e| not_applied(invalid(e), &file, &backup))?;
    Ok((file, backup))
}

async fn change_params(
    ctx: Arc<AdminCtx>,
    id: String,
    body: ParamsBody,
) -> Result<Value, ApiError> {
    let reload = reloader(&ctx)?;
    // held until the reload: two edits must not write from the same reading
    let edit_lock = reload.edit.lock().await;
    let cfg = reload.config().await;
    if let Some(why) = read_only(&ctx, &reload, &cfg).await {
        let code = if ctx.runtime.as_ref().and_then(|r| r.instances()).is_none() {
            ErrorCode::EndpointNotSupported
        } else {
            ErrorCode::ConfigInvalid
        };
        return Err(ApiError::new(code, why));
    }
    let i = managed(&ctx).await?;
    let c = check_change(&ctx, &reload, &i, &id, &body.params).await?;
    if body.dry_run {
        return preview(&ctx, &i, &id, &c).await;
    }
    let (scope, resident, oracle) = (scope_name(c.scope), c.resident, c.oracle);
    if !c.edit.changes() {
        return Ok(json!({
            "profile": id, "dry_run": false, "written": false, "applied": false,
            "resident": resident, "change": Change::None, "scope": scope, "oracle": oracle,
            "statement": "nothing changes: the file already holds these values",
        }));
    }
    let (file, backup) = write(&reload, c.edit).await?;
    drop(edit_lock);
    ctx.shared.log(format!(
        ">>> TUNER: {id} written to {} (backup {})",
        file.display(),
        backup.display()
    ));
    let task = tokio::spawn(apply(ctx.clone(), i, id.clone(), body.force));
    let done = task
        .await
        .map_err(|e| ApiError::new(ErrorCode::Internal, format!("the apply ended early: {e}")))
        .and_then(|r| r);
    let a = done.map_err(|e| {
        let e = not_applied(e, &file, &backup);
        ctx.shared.log(format!(">>> TUNER ERROR: {}", e.message));
        e
    })?;
    ctx.shared.log(format!(">>> TUNER: {id}: {}", a.statement));
    Ok(json!({
        "profile": id,
        "dry_run": false,
        "written": true,
        "applied": a.applied,
        "resident": a.applied,
        "change": a.change,
        "statement": a.statement,
        "scope": scope,
        "file": file,
        "backup": backup,
        "active_at_start": a.active_at_start,
        "cancelled": a.cancelled,
        "oracle": oracle,
    }))
}

/// `POST /admin/profile/{id}/params`: `{"params": {name: value | null}, "dry_run", "force"}`.
async fn params_route(
    State(ctx): State<Arc<AdminCtx>>,
    Path(id): Path<String>,
    Json(body): Json<ParamsBody>,
) -> Response {
    match change_params(ctx, id, body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /admin/models` (F3): every profile with its availability and the oracle's forecast.
async fn models(State(ctx): State<Arc<AdminCtx>>) -> Response {
    let reload = match reloader(&ctx) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    let cfg = reload.config().await;
    let checks = match &ctx.api {
        Some(api) => api.profile_checks().await,
        None => Err("this admin API has no control API".to_string()),
    };
    let checks = match checks {
        Ok(c) => c,
        Err(e) => return ApiError::new(ErrorCode::Internal, e).into_response(),
    };
    let mut rows = Vec::new();
    for (id, p) in &cfg.profiles {
        let oracle = match &ctx.api {
            Some(api) => api.consult_oracle(id).await,
            None => None,
        };
        let unavailable = checks.get(id).and_then(|c| c.as_ref().err());
        rows.push(ModelRow {
            id: id.clone(),
            runtime: p.runtime.clone(),
            model: p.model.display().to_string(),
            serve: p.serve,
            available: unavailable.is_none(),
            code: unavailable.map(|u| u.code.to_string()),
            reason: unavailable.map(|u| u.reason.clone()),
            oracle_note: oracle
                .is_none()
                .then(|| "not measured: the profile is not in the control API's table".into()),
            oracle,
        });
    }
    Json(rows).into_response()
}

#[cfg(test)]
mod tests {
    use super::read_only_reason;

    /// Verifies: REQ-TUI-004/AC3
    #[test]
    fn the_operators_preset_alone_makes_the_tuner_read_only() {
        assert_eq!(read_only_reason(false, false, false), None);
        let why = read_only_reason(false, false, true).unwrap_or_default();
        assert!(why.contains("router_ini"), "{why}");
        for (v1, external) in [(true, false), (true, true)] {
            let why = read_only_reason(v1, external, true).unwrap_or_default();
            assert!(why.contains("config migrate"), "{why}");
        }
    }
}
