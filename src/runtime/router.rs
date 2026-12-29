//! What the router says about its models (REQ-RT-022/AC2) and what its `--help` says it can do.
//! The status format is the one in the captures under `tests/fixtures/captures`: every entry of
//! `GET /models` has `"status": {"value": "<state>", ...}`. Older builds, and the legacy form of
//! the fake runtime, send `"status": "<state>"`; both are read (fixes BD-32).
use super::worker_watch::{Verdict, WorkerWatch};
use crate::proxy::KeyGate;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often a model that the router was told to load is checked for READY.
const LOAD_POLL: Duration = Duration::from_millis(250);

const WORKER_ENDED: &str = "the worker process ended during the load";

/// The models the daemon itself loaded (REQ-RT-022/AC3). Every load path (ensure, preload,
/// hot-swap, `Instances::load_model`) records its model here, so the reconcile never treats the
/// daemon's own model as foreign. Clones share one set.
#[derive(Debug, Clone, Default)]
pub struct LoadedModels(Arc<Mutex<BTreeSet<String>>>);

impl LoadedModels {
    fn set(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A load of `id` begins or `id` is being served: it is ours from now on.
    pub fn add(&self, id: &str) {
        self.set().insert(id.to_string());
    }

    /// A load of `id` begins: it is ours from now on. Returns whether it already was.
    pub fn begin(&self, id: &str) -> bool {
        !self.set().insert(id.to_string())
    }

    /// The load that `begin` started failed: forget `id`, unless it was ours before (then it may
    /// still be resident and serving, and must not look foreign).
    pub fn failed(&self, id: &str, was_ours: bool) {
        if !was_ours {
            self.remove(id);
        }
    }

    /// `id` is loaded and the router holds one model (`--models-max 1`): nothing else is ours.
    pub fn only(&self, id: &str) {
        let mut s = self.set();
        s.clear();
        s.insert(id.to_string());
    }

    pub fn remove(&self, id: &str) {
        self.set().remove(id);
    }

    pub fn clear(&self) {
        self.set().clear();
    }

    pub fn snapshot(&self) -> BTreeSet<String> {
        self.set().clone()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.set().contains(id)
    }
}

/// Does this answer to the warm request mean that the router refuses to load the model itself
/// (a router started with `--no-models-autoload`)? No capture pins the status, so a 4xx or a 503
/// counts; another 5xx is a load that failed (an OOM, a crash) and is not tried again.
pub fn refuses_autoload(status: reqwest::StatusCode) -> bool {
    status.is_client_error() || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
}

/// Load `id` through the router: `POST /models/load {"model": id}`, then wait until the router
/// lists it as READY. A load that is not READY at `budget`, or that the router reports as
/// failed, is an error: no waiting for ever. A load whose worker process is dead while the
/// router still lists it (`worker_watch`) is unloaded and reported at once.
pub async fn load_via_router(
    http: &reqwest::Client,
    base: &str,
    bearer: Option<&str>,
    id: &str,
    budget: Duration,
    gate: &KeyGate,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + budget;
    let auth = |r: reqwest::RequestBuilder| match bearer {
        Some(tok) => r.bearer_auth(tok),
        None => r,
    };
    gate.open_by(deadline).await?;
    let r = auth(http.post(format!("{base}/models/load")))
        .json(&serde_json::json!({ "model": id }))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("POST /models/load failed: {e}"))?;
    if !r.status().is_success() {
        return Err(format!("POST /models/load returned {}", r.status()));
    }
    let mut worker = WorkerWatch::default();
    loop {
        gate.open_by(deadline).await?;
        let listing = match auth(http.get(format!("{base}/models")))
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            Ok(b) => b.json::<Value>().await.ok(),
            Err(_) => None,
        };
        // a child that died is listed `unloaded` with `failed: true`; the router's `load` sets
        // a new status before it answers, so the flag is this load's
        let died = listing
            .as_ref()
            .and_then(|l| l["data"].as_array())
            .is_some_and(|d| {
                d.iter()
                    .any(|m| m["id"] == id && m["status"]["failed"] == true)
            });
        if died {
            return Err("the router reports the load failed".into());
        }
        let state = listing
            .as_ref()
            .map(parse_models)
            .and_then(|ms| ms.into_iter().find(|m| m.id == id))
            .map(|m| m.state);
        match state {
            Some(Ok(UnitState::Ready)) => return Ok(()),
            Some(Ok(UnitState::Failed)) => return Err("the router reports the load failed".into()),
            Some(Ok(UnitState::Loading)) => match worker.loading(gate.guard_pid()).await {
                Verdict::Wait => {}
                Verdict::GiveUp => return Err(WORKER_ENDED.into()),
                Verdict::Unload => {
                    let unload = http.post(format!("{base}/models/unload"));
                    unload_dead(auth(unload), id).await;
                }
            },
            Some(Ok(UnitState::Unloaded)) if worker.unload_was_sent() => {
                return Err(WORKER_ENDED.into());
            }
            _ => worker.not_loading(),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("{id} was not loaded in time"));
        }
        tokio::time::sleep(LOAD_POLL).await;
    }
}

/// Tell the router to unload `id`, whose worker is dead: that makes it see the exit. A refusal
/// is only logged: the watch ends the load then.
async fn unload_dead(request: reqwest::RequestBuilder, id: &str) {
    tracing::warn!(
        "runtime: the worker process of {id} ended while the router still lists the load; \
         unloading it"
    );
    let sent = request
        .json(&serde_json::json!({ "model": id }))
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    if let Err(e) = sent.and_then(reqwest::Response::error_for_status) {
        tracing::warn!("runtime: POST /models/unload of {id}: {e}");
    }
}

/// The states of a resident unit (Appendix E).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    Unloaded,
    Loading,
    Ready,
    Draining,
    Unloading,
    Failed,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ModelStateError {
    #[error("the model entry has no status")]
    NoStatus,
    #[error("the router reported the status {0:?}, which is not one of the known values")]
    Unknown(String),
}

/// One model as the router lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelState {
    pub id: String,
    pub state: Result<UnitState, ModelStateError>,
}

impl ModelState {
    /// The unit state of a model entry. Appendix E: `unloaded` and `sleeping` are UNLOADED;
    /// `loading` and `downloading` are LOADING; `loaded` is READY; `failed` is FAILED. A value
    /// that is none of these is an error, never a guess (INV-18).
    pub fn from_json(entry: &Value) -> Result<UnitState, ModelStateError> {
        let status = &entry["status"];
        let value = match status {
            Value::String(s) => s.as_str(),
            Value::Object(o) => o
                .get("value")
                .and_then(Value::as_str)
                .ok_or(ModelStateError::NoStatus)?,
            _ => return Err(ModelStateError::NoStatus),
        };
        match value {
            "unloaded" | "sleeping" => Ok(UnitState::Unloaded),
            "loading" | "downloading" => Ok(UnitState::Loading),
            "loaded" => Ok(UnitState::Ready),
            "failed" => Ok(UnitState::Failed),
            other => Err(ModelStateError::Unknown(other.into())),
        }
    }
}

/// Every entry of a `/models` or `/v1/models` body.
pub fn parse_models(body: &Value) -> Vec<ModelState> {
    body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().filter(|s| !s.is_empty())?;
            Some(ModelState {
                id: id.to_string(),
                state: ModelState::from_json(m),
            })
        })
        .collect()
}

/// The ids of the models that are READY.
pub fn ready_ids(body: &Value) -> Vec<String> {
    parse_models(body)
        .into_iter()
        .filter(|m| m.state == Ok(UnitState::Ready))
        .map(|m| m.id)
        .collect()
}

/// The router features of a `--help` text: a view of the capability set (`capability::from_help`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpFlags {
    /// Router mode with presets: `--models-preset` and `--models-max` are both listed.
    pub native_router: bool,
    /// `--no-models-autoload` is listed.
    pub no_autoload: bool,
}

impl HelpFlags {
    pub fn from_help(text: &str) -> HelpFlags {
        let caps = super::capability::from_help(text, "");
        HelpFlags {
            native_router: caps.has("native_router"),
            no_autoload: caps.has("no_autoload"),
        }
    }
}
