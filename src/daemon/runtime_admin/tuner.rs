//! `POST /admin/profile/{id}/params` (REQ-TUI-004, REQ-CFG-012): check, write, then apply. The
//! daemon decides what can be changed; a client only asks.
use super::super::admin::AdminCtx;
use super::super::profile_admin::source_facts;
use super::super::reload::{self, ReloadCtx};
use super::tuner_check::{Checked, check_change, invalid, write_error};
use super::unstopped_since;
use super::{api_error, managed};
use crate::config::ConfigV2;
use crate::config::Profile;
use crate::config::param_write::Edit;
use crate::error::{ApiError, ErrorCode};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::edit_apply::NextLoad;
use crate::runtime::instances::Instances;
use crate::runtime::switch::{Change, execute};
use crate::runtime::switch_target::prepare_profile;
use crate::runtime::tuner_controls::scope_name;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::watch;

pub(super) fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new().route("/admin/profile/{id}/params", post(params_route))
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

pub(super) async fn read_only(
    ctx: &AdminCtx,
    reload: &ReloadCtx,
    cfg: &ConfigV2,
) -> Option<String> {
    let path = reload.config_path();
    let read = tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| e.to_string())
        .and_then(|text| {
            text.parse::<toml::Table>()
                .map_err(|e| e.message().to_string())
        });
    let table = match read {
        Ok(t) => t,
        Err(e) => return Some(format!("read-only: cannot read the config: {e}")),
    };
    let v2 = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        == Some(2);
    let external = ctx.runtime.as_ref().and_then(|r| r.instances()).is_none();
    let operator_ini = cfg.legacy.router_ini.is_some() || ctx.upstream.router_ini.is_some();
    read_only_reason(!v2, external, operator_ini).map(str::to_string)
}

pub(super) fn reloader(ctx: &AdminCtx) -> Result<Arc<ReloadCtx>, ApiError> {
    ctx.reload.clone().ok_or_else(|| {
        ApiError::new(
            ErrorCode::EndpointNotSupported,
            "this admin API has no config",
        )
    })
}

/// The capabilities profile `id` is judged by, or why they are not known.
pub(super) async fn caps_of(
    ctx: &AdminCtx,
    id: &str,
    p: &Profile,
) -> Result<CapabilitySet, ApiError> {
    match ctx.runtime.as_ref().and_then(|r| r.instances()) {
        Some(i) => i.profile_caps(&p.runtime, id).await.map_err(api_error),
        None => Ok(source_facts(ctx, &p.runtime).await?.caps),
    }
}

#[derive(Debug, Deserialize)]
struct ParamsBody {
    params: BTreeMap<String, Value>,
    /// Of the preview or the screen that this change carries out (CR-24).
    #[serde(default)]
    stop_mark: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    force: bool,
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

/// Make the written profile take effect.
async fn apply(
    i: Arc<Instances>,
    id: String,
    force: bool,
    stop: watch::Receiver<u64>,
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
    let prepared = prepared.since(stop);
    let report = execute(&i, &prepared, force).await.map_err(api_error)?;
    Ok(Applied {
        applied: true,
        change: report.change,
        statement: report.change.statement().to_string(),
        active_at_start: report.active_at_start,
        cancelled: report.cancelled,
    })
}

/// The file holds the values but the runtime was not brought to them.
fn not_applied(e: ApiError, file: &std::path::Path, backup: Option<&std::path::Path>) -> ApiError {
    let reason = e.message;
    let held = match backup {
        Some(b) => format!(
            "the profile was written to {} (backup {})",
            file.display(),
            b.display()
        ),
        None => format!("{} already holds these values", file.display()),
    };
    ApiError::new(
        e.code,
        format!("{held} but they were NOT applied: {reason}"),
    )
    .details(json!({
        "written": backup.is_some(),
        "applied": false,
        "reason": reason,
        "file": file,
        "backup": backup,
    }))
}

/// Write the file, when it does not hold the values yet, and reload the config. The result
/// names the file and, when it was written, the backup.
async fn write(reload: &ReloadCtx, edit: Edit) -> Result<(PathBuf, Option<PathBuf>), ApiError> {
    let file = edit.path.clone();
    let backup = if edit.changes() {
        let backup = tokio::task::spawn_blocking(move || edit.commit())
            .await
            .map_err(|e| ApiError::new(ErrorCode::Internal, format!("the write task failed: {e}")))?
            .map_err(write_error)?;
        Some(backup)
    } else {
        None
    };
    reload::reload_config(reload)
        .await
        .map_err(|e| not_applied(invalid(e), &file, backup.as_deref()))?;
    Ok((file, backup))
}

/// The whole change: check, write under the edit lock, reload, apply. It runs in its own task,
/// so a client that goes away cannot leave it half done.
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
    let then = i.stop_mark();
    let c = check_change(&ctx, &reload, &i, &id, &body.params).await?;
    if body.dry_run {
        let mut v = preview(&ctx, &i, &id, &c).await?;
        v["stop_mark"] = json!(then);
        return Ok(v);
    }
    // the signal first, so that no stop falls between the two; nothing is written after one
    let stop = i.stop_signal();
    unstopped_since(&i, body.stop_mark.as_deref())?;
    let (scope, oracle) = (scope_name(c.scope), c.oracle);
    // a failed reload comes after the write: the log must say so, also when the client left
    let (file, backup) = write(&reload, c.edit).await.inspect_err(|e| {
        ctx.shared
            .log(format!(">>> TUNER ERROR: {id}: {}", e.message))
    })?;
    drop(edit_lock);
    if let Some(backup) = &backup {
        ctx.shared.log(format!(
            ">>> TUNER: {id} written to {} (backup {})",
            file.display(),
            backup.display()
        ));
    }
    let done = apply(i, id.clone(), body.force, stop).await;
    let a = done.map_err(|e| {
        let e = not_applied(e, &file, backup.as_deref());
        ctx.shared.log(format!(">>> TUNER ERROR: {}", e.message));
        e
    })?;
    ctx.shared.log(format!(">>> TUNER: {id}: {}", a.statement));
    Ok(json!({
        "profile": id,
        "dry_run": false,
        "written": backup.is_some(),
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
    let shared = ctx.shared.clone();
    crate::daemon::detached::to_the_end(shared, async move {
        match change_params(ctx, id, body).await {
            Ok(v) => Json(v).into_response(),
            Err(e) => e.into_response(),
        }
    })
    .await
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
