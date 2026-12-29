//! `GET /admin/runtimes`: each runtime with its capabilities and fingerprint.
use super::{AdminCtx, managed};
use crate::config::RuntimeDef;
use crate::runtime::capability::CapabilitySet;
use crate::runtime::external::{External, configured, report};
use crate::runtime::facts::RuntimeFacts;
use crate::runtime::fingerprint::Fingerprint;
use crate::runtime::pinned::Pinned;
use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::sync::Arc;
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
pub(super) async fn list(State(ctx): State<Arc<AdminCtx>>) -> Response {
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
        let mut facts = i.runtime_facts(id).await.map_err(|e| e.to_string());
        let live = i.live(id);
        // what the running API showed is of the configured file only while that one runs
        if let (Ok(f), Some(live)) = (facts.as_mut(), live.as_deref())
            && !live.differs(&def.server, Some(&f.fingerprint))
            && let Some(api) = live.api.get()
        {
            f.caps.merge_api(api);
        }
        let mut entry = row(id, def, is_active, facts.clone());
        if let Some(live) = live {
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
