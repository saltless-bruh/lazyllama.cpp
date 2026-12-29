//! The tuner's read routes (REQ-TUI-003, -004): `GET /admin/tuner` (the controls of one
//! profile) and `GET /admin/models` (F3).
use super::super::admin::AdminCtx;
use super::tuner::{caps_of, read_only, reloader};
use crate::error::{ApiError, ErrorCode};
use crate::model::views::{ModelRow, TunerView};
use crate::runtime::tuner_controls::controls_of;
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
        read_only: read_only(&ctx, &reload, &cfg).await,
        resident: None,
        resident_reason: None,
        restarts_on_change: false,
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
        match ctx.runtime.as_ref().and_then(|r| r.instances()) {
            Some(i) => match i.holds(id).await {
                Ok(held) => out.resident = Some(held),
                // not known, not "no"
                Err(e) => out.resident_reason = Some(format!("cannot list the runtime: {e}")),
            },
            None => out.resident_reason = Some("this daemon does not run the runtime".into()),
        }
        if let (Some(true), Some(i)) = (
            out.resident,
            ctx.runtime.as_ref().and_then(|r| r.instances()),
        ) {
            out.restarts_on_change = i.rebuild_restarts(id).await;
        }
        out.controls = controls_of(p, &caps, &models);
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
