//! The checks of a tuner change (REQ-CFG-012, REQ-TUI-004), all made before anything is
//! written: names and types against the registry, the runtime's capabilities, the oracle and
//! what the runtime holds, then the edit of the file.
use super::super::admin::AdminCtx;
use super::super::reload::ReloadCtx;
use super::api_error;
use crate::config::param_write::{self, Changes, Edit, ParamWriteError};
use crate::config::{ConfigV2, Profile};
use crate::error::{ApiError, ErrorCode};
use crate::model::params::{self, Scope};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::instances::Instances;
use crate::runtime::switch::SwitchError;
use crate::runtime::tuner_controls::{effective_scope, false_writes_nothing};
use crate::runtime::validate::ServeMode;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(super) fn invalid(message: String) -> ApiError {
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
            Value::Bool(false) if params::lookup(name).is_some_and(false_writes_nothing) => {
                return Err(invalid(format!(
                    "{name}: false writes no flag, so it would change nothing; send null for \
                     the default"
                )));
            }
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

/// The scope of the whole change on this runtime: the strongest of its params.
fn scope_of(changes: &Changes, caps: &CapabilitySet) -> Scope {
    let restarts = changes
        .keys()
        .filter_map(|n| params::lookup(n))
        .any(|s| effective_scope(s.scope, caps) == Scope::Process);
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
pub(super) struct Checked {
    pub(super) edit: Edit,
    pub(super) scope: Scope,
    pub(super) resident: bool,
    pub(super) next: ConfigV2,
    pub(super) caps: CapabilitySet,
    pub(super) oracle: Value,
}

pub(super) async fn check_change(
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
    let def = cfg.runtimes.get(&profile.runtime);
    let backend = i
        .backend_of(&p.runtime)
        .map_err(|e| api_error(SwitchError::Refused(e)))?;
    backend
        .validate_profile(&profile, def, &caps, mode)
        .map_err(|e| api_error(e.into()))?;
    let oracle = consult(ctx, id).await?;
    let resident = i.holds(id).await.map_err(|e| {
        ApiError::new(
            ErrorCode::RuntimeStartFailed,
            format!("cannot tell what the runtime holds; nothing was written: {e}"),
        )
    })?;
    let scope = scope_of(&changes, &caps);
    let mut next = (*cfg).clone();
    next.profiles.insert(id.to_string(), profile);
    i.preflight_change(&next, id, &caps).map_err(api_error)?;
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

pub(super) fn write_error(e: ParamWriteError) -> ApiError {
    match e {
        ParamWriteError::UnknownProfile(p) => {
            ApiError::new(ErrorCode::ModelNotFound, format!("unknown profile {p:?}"))
        }
        e => invalid(e.to_string()),
    }
}
