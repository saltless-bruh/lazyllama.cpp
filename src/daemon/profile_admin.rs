//! Admin routes that read or write a profile: `profile show` and `profile derive-baseline`
//! (REQ-CLI-001, REQ-PROF-006).
use super::admin::AdminCtx;
use super::runtime_admin::{api_error, managed};
use crate::error::{ApiError, ErrorCode};
use crate::runtime::backend::StartError;
use crate::runtime::extra_args::{redact, shown};
use crate::runtime::facts::RuntimeFacts;
use crate::runtime::switch::SwitchError;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::get, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/profile/derive-baseline", post(derive))
        .route("/admin/profile/{id}", get(show))
}

#[derive(Debug, Deserialize)]
struct DeriveBody {
    profile: String,
    #[serde(rename = "as")]
    new_id: String,
}

/// The facts of `runtime`: of the managed instances, else of the configured binary. A binary
/// that cannot be probed refuses with the probe's reason.
pub(super) async fn source_facts(ctx: &AdminCtx, runtime: &str) -> Result<RuntimeFacts, ApiError> {
    let facts = match ctx.runtime.as_ref().and_then(|r| r.external_probe()) {
        Some(e) => e.facts(runtime).await.map_err(StartError::Unit),
        None => managed(ctx).await?.runtime_facts(runtime).await,
    };
    facts.map_err(|e| api_error(SwitchError::Refused(e)))
}

/// `POST /admin/profile/derive-baseline` (REQ-PROF-006/AC1): add the baseline profile to the
/// config file, then reload so the daemon sees it.
async fn derive(State(ctx): State<Arc<AdminCtx>>, Json(b): Json<DeriveBody>) -> Response {
    super::detached::to_the_end(ctx.shared.clone(), write_baseline(ctx, b)).await
}

async fn write_baseline(ctx: Arc<AdminCtx>, b: DeriveBody) -> Response {
    let Some(reload) = ctx.reload.clone() else {
        return ApiError::new(
            ErrorCode::EndpointNotSupported,
            "this admin API has no config",
        )
        .into_response();
    };
    // held to the end: two derives must not write from the same reading
    let _edit = reload.edit.lock().await;
    let cfg = reload.config().await;
    let Some(source) = cfg.profiles.get(&b.profile) else {
        return ApiError::new(
            ErrorCode::ModelNotFound,
            format!("unknown profile {:?}", b.profile),
        )
        .into_response();
    };
    // The explicit off switch of a default-on feature depends on what the runtime reports.
    let facts = match source_facts(&ctx, &source.runtime).await {
        Ok(f) => f,
        Err(e) => return e.into_response(),
    };
    let mut base = crate::model::params::derive_baseline(source, &facts.caps);
    let def = cfg.runtimes.get(&source.runtime);
    let runtime_env = def.map(|r| r.env.clone()).unwrap_or_default();
    // the globals reach a model only through the preset that the daemon generates
    let generated = ctx
        .runtime
        .as_ref()
        .and_then(|r| r.external_probe())
        .is_none()
        && facts.caps.has("native_router")
        && cfg.legacy.router_ini.is_none()
        && ctx.upstream.router_ini.is_none();
    let globals = def
        .filter(|_| generated)
        .map(|r| r.preset_globals.clone())
        .unwrap_or_default();
    let mut gaps = crate::model::params::baseline_gaps(&base, &facts.caps, &runtime_env);
    gaps.extend(crate::model::params::preset_global_gaps(
        &base,
        &facts.caps,
        &globals,
    ));
    let not_expressed: Vec<Value> = gaps
        .into_iter()
        .map(|(param, reason)| json!({ "param": param, "reason": reason }))
        .collect();
    if base.description.is_none() {
        base.description = Some(format!("baseline of {}", b.profile));
    }
    let existing: Vec<String> = cfg
        .profiles
        .keys()
        .chain(cfg.helpers.keys())
        .cloned()
        .collect();
    let path = reload.config_path();
    let env = |k: &str| std::env::var(k).ok();
    let new_id = b.new_id.clone();
    let written = {
        let (path, id) = (path.clone(), new_id.clone());
        tokio::task::spawn_blocking(move || {
            crate::config::profile_write::add_profile(&path, &id, &base, &existing, &env)
                .map_err(|e| e.to_string())
        })
        .await
    };
    let added = match written {
        Ok(Ok(a)) => a,
        Ok(Err(e)) => {
            return ApiError::new(ErrorCode::ConfigInvalid, e).into_response();
        }
        Err(e) => {
            return ApiError::new(ErrorCode::Internal, format!("the write task failed: {e}"))
                .into_response();
        }
    };
    ctx.shared.log(format!(
        ">>> PROFILE: baseline {new_id} derived from {} into {}",
        b.profile,
        path.display()
    ));
    let reloaded = super::reload::reload_config(&reload).await;
    Json(json!({
        "profile": b.profile,
        "derived": new_id,
        "file": path,
        "backup": added.backup,
        "reloaded": reloaded.as_ref().map(|r| r.revision).ok(),
        "reload_error": reloaded.err(),
        "not_expressed": not_expressed,
    }))
    .into_response()
}

/// `GET /admin/profile/{id}`: the profile as configured; env values that look secret are
/// withheld, and the resolved arguments are shown when the runtime can be probed.
async fn show(State(ctx): State<Arc<AdminCtx>>, Path(id): Path<String>) -> Response {
    let cfg = match (
        &ctx.reload,
        ctx.runtime.as_ref().and_then(|r| r.instances()),
    ) {
        (Some(r), _) => r.config().await,
        (None, Some(i)) => i.config(),
        (None, None) => {
            return ApiError::new(ErrorCode::EndpointNotSupported, "no config to show")
                .into_response();
        }
    };
    let Some(p) = cfg.profiles.get(&id) else {
        return ApiError::new(ErrorCode::ModelNotFound, format!("unknown profile {id:?}"))
            .into_response();
    };
    let env: serde_json::Map<String, Value> = p
        .process_env
        .iter()
        .map(|(k, v)| {
            let shown = if crate::config::secret_key(k) {
                "<withheld>"
            } else {
                v
            };
            (k.clone(), json!(shown))
        })
        .collect();
    let mut extra_args = shown(&p.extra_args, None);
    let (resolved, note) = match ctx.runtime.as_ref().and_then(|r| r.instances()) {
        None => (
            Value::Null,
            Some("external mode: the unit sets the arguments; none are resolved".to_string()),
        ),
        Some(i) => match i.runtime_facts(&p.runtime).await {
            Err(e) => (Value::Null, Some(e.to_string())),
            Ok(f) => match i.resolve_with(&id, &f.caps, Some(&f.fingerprint)) {
                Ok(r) => (
                    {
                        let caps = Some(&f.caps);
                        extra_args = shown(&p.extra_args, caps);
                        // `extra_args` end the list: shown as their own list is
                        let typed = r.args.len().saturating_sub(p.extra_args.len());
                        let mut args = redact(&r.args[..typed], caps, &mut Vec::new());
                        args.extend(extra_args.iter().cloned());
                        json!({ "args": args, "env_hash": crate::runtime::env::hex(&r.env.hash()),
                            "resolved_hash": r.resolved_hash, "fingerprint": r.fingerprint })
                    },
                    None,
                ),
                Err(e) => (Value::Null, Some(e.to_string())),
            },
        },
    };
    Json(json!({
        "id": id,
        "runtime": p.runtime,
        "model": p.model,
        "serve": p.serve,
        "description": p.description,
        "est_vram_gb": p.est_vram_gb,
        "est_ram_gb": p.est_ram_gb,
        "params": p.params,
        "extra_args": extra_args,
        "process_env": env,
        "resolved": resolved,
        "resolved_note": note,
    }))
    .into_response()
}
