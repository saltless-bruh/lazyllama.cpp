//! `POST /admin/runtime/validate` and `/admin/runtime/promote` (REQ-RT-012, REQ-RT-013,
//! REQ-CLI-001).
use super::super::admin::AdminCtx;
use super::super::{reload, token};
use super::managed;
use crate::config::promote_write::{self, PromoteWriteError};
use crate::error::{ApiError, ErrorCode};
use crate::runtime::channels::{self, ChooseError, Chosen, PromoteRefusal};
use crate::runtime::instances::Instances;
use crate::runtime::validation_run::{self, Job, ValidateError};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/runtime/validate", post(validate))
        .route("/admin/runtime/promote", post(promote))
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

fn choose_error(e: ChooseError) -> ApiError {
    let code = match &e {
        ChooseError::UnknownRuntime(_) => ErrorCode::RuntimeNotFound,
        ChooseError::Capability { .. } => ErrorCode::RuntimeCapabilityMissing,
        ChooseError::Model { .. } => ErrorCode::ModelNotFound,
        ChooseError::Probe(_) => ErrorCode::RuntimeStartFailed,
        ChooseError::NoProfile(_) => ErrorCode::ConfigInvalid,
    };
    ApiError::new(code, e.to_string())
}

#[derive(Debug, Deserialize)]
struct ValidateBody {
    runtime: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    dry_run: bool,
}

/// The oracle's refusal of the chosen profile, as `profile apply` gives it.
async fn oracle(ctx: &AdminCtx, profile: &str) -> Result<(), ApiError> {
    let Some(api) = &ctx.api else {
        return Ok(());
    };
    match api.consult_oracle(profile).await.filter(|v| !v.ok) {
        Some(v) => Err(ApiError::new(
            ErrorCode::OracleRejected,
            format!(
                "'{profile}' needs ~{:.1} GB VRAM (have {:.1}) / ~{:.1} GB RAM (have {:.1}); refusing to validate (would OOM)",
                v.need_vram_gb, v.total_vram_gb, v.need_ram_gb, v.total_ram_gb
            ),
        )
        .details(json!({ "oracle": v }))),
        None => Ok(()),
    }
}

/// The job of one validation: its records, its own scratch directory and key.
fn job(ctx: &AdminCtx, i: &Instances, b: ValidateBody, chosen: Chosen) -> std::io::Result<Job> {
    let cfg = i.config();
    let scratch_dir = crate::storage::presets::state_dir(&env)
        .join("scratch")
        .join(token::random_hex()?);
    std::fs::create_dir_all(&scratch_dir)?;
    let key = token::random_hex()?;
    let key_file = scratch_dir.join("runtime.key");
    token::write_private(&key_file, &key)?;
    Ok(Job {
        runtime: b.runtime,
        chosen,
        force: b.force,
        records: crate::storage::records::dir(&cfg, &env),
        scratch_dir,
        key,
        key_file,
        ports: crate::runtime::scratch::free_ports([cfg.upstream.port, cfg.daemon.port]),
        hardware: channels::hardware(&ctx.shared.host),
    })
}

/// `POST /admin/runtime/validate` (REQ-RT-012/AC1). Managed mode only.
async fn validate(State(ctx): State<Arc<AdminCtx>>, Json(b): Json<ValidateBody>) -> Response {
    match start_validation(&ctx, b).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn start_validation(ctx: &AdminCtx, b: ValidateBody) -> Result<Response, ApiError> {
    let i = managed(ctx).await?;
    let chosen = channels::choose(&i, &b.runtime)
        .await
        .map_err(choose_error)?;
    oracle(ctx, &chosen.profile).await?;
    if b.dry_run {
        let running = i.main_pid().await.is_some();
        let statement = if running {
            format!(
                "the runtime will be stopped while {} is validated with profile {}, then restored",
                b.runtime, chosen.profile
            )
        } else {
            format!(
                "{} is validated with profile {}; the main runtime is not running and stays stopped",
                b.runtime, chosen.profile
            )
        };
        return Ok(Json(json!({
            "change": if running { "validate" } else { "none" },
            "statement": statement,
            "runtime": b.runtime,
            "profile": chosen.profile,
            "dry_run": true,
        }))
        .into_response());
    }
    let job = job(ctx, &i, b, chosen).map_err(|e| {
        ApiError::new(
            ErrorCode::Internal,
            format!("cannot prepare the validation: {e}"),
        )
    })?;
    // The run has its own task, so that it restores the runtime when this request is dropped;
    // the drop closes `gone`, which tells it to give up.
    let (alive, gone) = tokio::sync::oneshot::channel();
    let done = tokio::spawn(validation_run::run(i, job, gone)).await;
    drop(alive);
    let report = done
        .map_err(|e| {
            ApiError::new(
                ErrorCode::Internal,
                format!("the validation ended early: {e}"),
            )
        })?
        .map_err(|e| {
            ctx.shared.log(format!(">>> VALIDATE ERROR: {e}"));
            validate_error(e)
        })?;
    Ok(Json(report).into_response())
}

fn validate_error(e: ValidateError) -> ApiError {
    let code = match &e {
        ValidateError::Record(_) => ErrorCode::Internal,
        _ => ErrorCode::RuntimeStartFailed,
    };
    ApiError::new(code, e.to_string())
}

#[derive(Debug, Deserialize)]
struct PromoteBody {
    candidate: String,
    target: String,
}

fn write_error(e: PromoteWriteError) -> ApiError {
    ApiError::new(ErrorCode::ConfigInvalid, e.to_string())
}

/// The keys of a runtime that a promotion replaces, as configured.
fn build_json(def: &crate::config::RuntimeDef) -> Value {
    json!({
        "server": def.server,
        "bench": def.bench,
        "moe_trace": def.moe_trace,
        "root": def.root,
        "branch": def.branch,
        "repository": def.repository,
        "capability_overrides": def.capability_overrides,
    })
}

/// `POST /admin/runtime/promote` (REQ-RT-013): a config edit, in both modes. Nothing restarts.
async fn promote(State(ctx): State<Arc<AdminCtx>>, Json(b): Json<PromoteBody>) -> Response {
    match do_promote(&ctx, b).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn do_promote(ctx: &AdminCtx, b: PromoteBody) -> Result<Value, ApiError> {
    let Some(reload) = ctx.reload.clone() else {
        return Err(ApiError::new(
            ErrorCode::EndpointNotSupported,
            "this admin API has no config",
        ));
    };
    if b.candidate == b.target {
        return Err(ApiError::new(
            ErrorCode::ConfigInvalid,
            "the candidate and the target are the same runtime",
        ));
    }
    // held to the end: no other config writer works from the same reading
    let _edit = reload.edit.lock().await;
    let path = reload.config_path();
    let reading = promote_write::read(&path, &env).map_err(write_error)?;
    let def = |id: &str| {
        reading.config.runtimes.get(id).cloned().ok_or_else(|| {
            ApiError::new(
                ErrorCode::RuntimeNotFound,
                format!("unknown runtime {id:?}"),
            )
        })
    };
    let (candidate, target) = (def(&b.candidate)?, def(&b.target)?);
    let records = crate::storage::records::dir(&reading.config, &env);
    let allowed = channels::allowed(&b.candidate, &candidate.server, &records)
        .await
        .map_err(|e: PromoteRefusal| ApiError::new(ErrorCode::ValidationRequired, e.to_string()))?;
    for d in &allowed.damaged {
        ctx.shared.log(format!(">>> PROMOTE: damaged record {d}"));
    }
    let rewrite =
        promote_write::rewrite(&reading, &b.candidate, &b.target, &env).map_err(write_error)?;
    let changed = rewrite.changes();
    // nothing to write: no backup of an unchanged file either
    let backup = if changed {
        let written = tokio::task::spawn_blocking(move || promote_write::commit(&rewrite))
            .await
            .map_err(|e| {
                ApiError::new(ErrorCode::Internal, format!("the write task failed: {e}"))
            })?;
        Some(written.map_err(write_error)?)
    } else {
        None
    };
    ctx.shared.log(format!(
        ">>> PROMOTE: {} into {} (record {})",
        b.candidate,
        b.target,
        allowed.record.display()
    ));
    let reloaded = reload::reload_config(&reload).await;
    let running = ctx.runtime.as_ref().and_then(|r| r.instances());
    let active = match &running {
        Some(i) => Some(
            i.current_unit()
                .await
                .is_some_and(|u| u.runtime == b.target),
        ),
        None => None,
    };
    let next = match active.filter(|_| changed) {
        Some(true) => Some(
            "the old build still runs; `lazyllama service restart` starts the promoted one"
                .to_string(),
        ),
        Some(false) => Some(format!(
            "`lazyllama runtime use {}` starts the promoted build",
            b.target
        )),
        None if changed => {
            Some("external mode: the service unit decides which build runs".to_string())
        }
        None => Some(format!(
            "{:?} has this build already; nothing changed",
            b.target
        )),
    };
    let env_differs = candidate.env != target.env;
    Ok(json!({
        "candidate": b.candidate,
        "target": b.target,
        "binary_sha256": allowed.build.server_sha256,
        "record": allowed.record,
        "damaged_records": allowed.damaged,
        "file": path,
        "backup": backup,
        "changed": changed,
        "previous": changed.then(|| build_json(&target)),
        "env_differs": env_differs,
        "env_note": env_differs.then(|| format!(
            "the env of {:?} stays; the validation ran with the env of {:?}",
            b.target, b.candidate
        )),
        "active": active,
        "next": next,
        "reloaded": reloaded.as_ref().map(|r| r.revision).ok(),
        "reload_error": reloaded.err(),
    }))
}
