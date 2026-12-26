//! The tuner's read routes (REQ-TUI-003, -004): `GET /admin/tuner` (the controls of one
//! profile) and `GET /admin/models` (F3).
use super::super::admin::AdminCtx;
use super::tuner::{caps_of, read_only, reloader, scope_name};
use crate::config::Profile;
use crate::error::{ApiError, ErrorCode};
use crate::model::controls::{CONTROLS, Control};
use crate::model::params::{self, Kind};
use crate::model::views::{ControlView, ModelRow, TunerView, ValueKind};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::validate;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Json, routing::get};
use serde::Deserialize;
use std::sync::Arc;

pub(super) fn routes() -> axum::Router<Arc<AdminCtx>> {
    axum::Router::new()
        .route("/admin/tuner", get(view))
        .route("/admin/models", get(models))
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
