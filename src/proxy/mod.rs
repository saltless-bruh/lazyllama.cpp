//! HTTP proxy and control API handlers (extracted in T2.3).
//!
//! LazyLlama's headless control API sits in FRONT of llama.cpp's native router
//! (`llama-server --models-preset presets.ini --models-max 1`). The router already does the
//! hot-swap; this layer adds the VRAM/RAM oracle, a deterministic "ensure resident", a
//! load-progress SSE stream and the guarded OpenAI-compatible chat proxy.
//!
//! Layout: `routes` (route table, `serve`), `ensure` (ensure/status core), `openai` (chat,
//! models), `helper_routes` (embeddings, rerank), `health`, `envelope` (error-envelope
//! extractors), `auth`, `streaming`.

use std::collections::HashMap;

use serde::Deserialize;
use tokio::sync::{Mutex, mpsc};

use crate::events::Event;

pub mod auth;
mod availability;
mod body_budget;
mod body_guard;
mod body_idle;
pub(crate) use body_guard::{ClientCut, ConnectionSignals};
mod catalog;
mod ensure;
mod envelope;
mod failure_log;
mod group;
mod health;
mod helper_routes;
pub mod inflight;
mod key_gate;
pub mod keys;
mod load_task;
mod model_probe;
mod openai;
mod redact;
mod refused_body;
mod router_list;
mod routes;
pub mod streaming;
#[cfg(test)]
mod tests;

pub use catalog::Catalog;
pub use ensure::{EnsureOutcome, EnsureRequest, EnsureResponse, ProgressSink, Stage, StatusOut};
pub use inflight::{InFlight, InFlightGuard, RequestCounts};
pub use key_gate::KeyGate;
pub use routes::{HANDLER_PATHS, app, app_with_admin, router, router_with_admin, serve};
use streaming::ProxyLimits;

// ───────────────────────── profile metadata (oracle only) ─────────────────────────
// The router flags live in presets.ini. Here we only need what the ORACLE needs:
// the model file name (to match the router's loaded list) and footprint hints.
#[derive(Clone, Debug, Deserialize)]
pub struct ProfileMeta {
    pub model: String, // gguf filename — must match presets.ini
    #[serde(default)]
    pub offload: bool, // true if the preset uses -ot exps=CPU
    #[serde(default)]
    pub est_vram_gb: Option<f64>,
    #[serde(default)]
    pub est_ram_gb: Option<f64>,
    /// `serve = false` keeps the profile out of `/v1/models` and refuses requests for it
    /// (REQ-PROF-007).
    #[serde(default = "serve_default")]
    pub serve: bool,
    /// The runtime binary of the profile; availability needs it (REQ-PRX-014/AC1).
    #[serde(default)]
    pub server: Option<std::path::PathBuf>,
    /// Are `model` and `server` the files this daemon runs? Not when an external router
    /// (`router_ini`, `router_base`) owns the models: the profile's path is then only a label
    /// for the oracle, so a missing file says nothing about the profile (INV-18).
    #[serde(default = "serve_default")]
    pub files_authoritative: bool,
    /// The profile itself, for validation against the probed capabilities (REQ-RT-008).
    #[serde(default)]
    pub profile: Option<crate::config::Profile>,
    /// The settings of the profile's runtime that reach the process, for the same validation.
    #[serde(default)]
    pub runtime: Option<crate::config::RuntimeDef>,
}

fn serve_default() -> bool {
    true
}

pub struct ControlApi {
    profiles: Catalog,
    /// What each probed runtime can do, for the availability of its profiles.
    board: crate::runtime::board::CapabilityBoard,
    router_base: String,                  // e.g. http://127.0.0.1:8080
    infer_bearer: Option<String>,         // bearer the router expects, if any
    keys: std::sync::Arc<keys::KeyStore>, // labeled keys, replaced by a config reload
    control_token: Option<String>,        // bearer required on THIS API (None = open on localhost)
    allow_query_token: bool, // `?token=` compat on GET /v1/ensure/stream (REQ-SEC-005/AC3)
    pub(crate) reserve_vram_gb: f64, // GPU headroom kept free (compute buffers)
    pub(crate) reserve_ram_gb: f64,
    tx: mpsc::Sender<Event>,
    http: reqwest::Client,
    limits: ProxyLimits,
    /// Request bodies in memory, all requests together (REQ-PRX-017).
    bodies: std::sync::Arc<body_budget::BodyBudget>,
    /// How long a relayed answer waits for its client to take data.
    client_stall: std::time::Duration,
    /// How long a request body may send nothing.
    body_idle: std::time::Duration,
    ensure_lock: std::sync::Arc<Mutex<()>>, // serialize ensures (don't fire two loads at once)
    /// Main-runtime requests streaming now; a runtime switch waits for it to reach 0.
    in_flight: std::sync::Arc<InFlight>,
    /// Set by the daemon: `/v1/status` is then built from daemon state (REQ-PRX-015/AC1).
    status_source: Option<std::sync::Arc<dyn StatusSource>>,
    /// Managed mode: the runtime's state; `ensure` waits while it starts (up to
    /// `model_load_ms`) and fails at once when it is down.
    upstream_ready: Option<tokio::sync::watch::Receiver<UpstreamState>>,
    /// How long a model load may take before `ensure` gives up (`timeouts.model_load_ms`).
    load_budget: std::time::Duration,
    /// Managed mode: the models this daemon loaded, shared with the runtime's reconcile.
    loaded: Option<crate::runtime::router::LoadedModels>,
    /// Managed mode: counts the operator's stops; a load under way ends at the next one.
    stops: Option<tokio::sync::watch::Receiver<u64>>,
    /// Managed mode: counts the runtime instances that have ended (see `KeyGate`).
    ends: Option<tokio::sync::watch::Receiver<u64>>,
    /// Managed mode: a request restarts the runtime for a profile of another env group.
    instances: Option<std::sync::Arc<crate::runtime::instances::Instances>>,
}

/// The managed runtime as the proxy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamState {
    /// Not running (stopped, crashed, or its start failed): requests fail at once.
    Down,
    /// Started and not yet healthy: requests wait.
    Starting,
    /// Has answered `/health`: requests go through.
    Up,
}

const NOT_RUNNING: &str =
    "RUNTIME_UNHEALTHY: the runtime is not running (stopped, crashed or failed to start)";

/// Daemon state as `/v1/status` fields (`daemon_state`, `runtime`, `resident`, …).
pub trait StatusSource: Send + Sync {
    fn status_fields(&self) -> serde_json::Map<String, serde_json::Value>;
    /// The helpers that the helper routes forward to; `None`: no daemon runs any.
    fn helpers(&self) -> Option<&crate::runtime::helper_board::HelperBoard> {
        None
    }
    /// `status.resident`, which a load writes; `None`: no daemon keeps one.
    fn resident(&self) -> Option<std::sync::Arc<crate::daemon::residency::ResidentSlot>> {
        None
    }
}

impl ControlApi {
    #[allow(
        clippy::too_many_arguments,
        reason = "ControlApi::new is replaced by the daemon config struct in T2.x"
    )]
    pub fn new(
        profiles: HashMap<String, ProfileMeta>,
        router_base: String,
        infer_bearer: Option<String>,
        control_token: Option<String>,
        reserve_vram_gb: f64,
        reserve_ram_gb: f64,
        tx: mpsc::Sender<Event>,
    ) -> Result<Self, String> {
        Ok(Self {
            profiles: Catalog::new(profiles),
            board: crate::runtime::board::CapabilityBoard::default(),
            router_base,
            infer_bearer,
            control_token,
            keys: std::sync::Arc::default(),
            allow_query_token: false,
            reserve_vram_gb,
            reserve_ram_gb,
            tx,
            http: streaming::upstream_client(&ProxyLimits::default())?,
            limits: ProxyLimits::default(),
            bodies: body_budget::BodyBudget::new(crate::config::MAX_BUFFERED_BYTES),
            client_stall: std::time::Duration::from_millis(crate::config::CLIENT_STALL_MS),
            body_idle: std::time::Duration::from_millis(crate::config::REQUEST_BODY_IDLE_MS),
            ensure_lock: std::sync::Arc::new(Mutex::new(())),
            in_flight: InFlight::new(),
            status_source: None,
            upstream_ready: None,
            load_budget: std::time::Duration::from_millis(crate::config::MODEL_LOAD_MS),
            loaded: None,
            stops: None,
            ends: None,
            instances: None,
        })
    }

    /// The probed capabilities that availability judges profiles by (REQ-PRX-014/AC2).
    pub fn capability_board(mut self, board: crate::runtime::board::CapabilityBoard) -> Self {
        self.board = board;
        self
    }

    /// Share the ensure lock and the in-flight counter with the runtime manager, so a switch
    /// serializes with loads and waits for the streams (REQ-RT-010/AC1, DEC-03).
    pub fn gate(
        mut self,
        lock: std::sync::Arc<Mutex<()>>,
        in_flight: std::sync::Arc<InFlight>,
    ) -> Self {
        self.ensure_lock = lock;
        self.in_flight = in_flight;
        self
    }

    /// The runtime that a request may restart (REQ-PROF-011/AC1).
    pub(crate) fn switches(
        mut self,
        i: std::sync::Arc<crate::runtime::instances::Instances>,
    ) -> Self {
        self.instances = Some(i);
        self
    }

    /// End a load under way when the operator stops the runtime.
    pub(crate) fn operator_stops(mut self, rx: tokio::sync::watch::Receiver<u64>) -> Self {
        self.stops = Some(rx);
        self
    }

    /// End a load under way when the runtime instance that it asked is gone.
    pub(crate) fn instance_ends(mut self, rx: tokio::sync::watch::Receiver<u64>) -> Self {
        self.ends = Some(rx);
        self
    }

    /// The oracle's decision on profile `id`, as `profile apply` reports it. `None`: the
    /// profile is not in this API's table (a reload has not reached it yet).
    pub async fn consult_oracle(&self, id: &str) -> Option<crate::model::oracle::OracleVerdict> {
        let prof = self.profiles.get(id)?;
        Some(self.verdict(&prof).await)
    }

    /// The main-runtime requests streaming and waiting now.
    pub fn request_counts(&self) -> RequestCounts {
        self.in_flight.counts()
    }

    /// The channel this API reports on: what is sent on it arrives in order with its events.
    pub(crate) fn events(&self) -> mpsc::Sender<Event> {
        self.tx.clone()
    }

    /// The profile table, shared with the config reload.
    pub fn catalog(&self) -> Catalog {
        self.profiles.clone()
    }

    /// Proxy timeouts and body limit (REQ-PRX-010, REQ-PRX-017); rebuilds the upstream client.
    pub fn limits(mut self, l: ProxyLimits) -> Result<Self, String> {
        self.http = streaming::upstream_client(&l)?;
        self.limits = l;
        Ok(self)
    }

    /// Opt in to `?token=` on `GET /v1/ensure/stream` only (default off).
    pub fn allow_query_token(mut self, allow: bool) -> Self {
        self.allow_query_token = allow;
        self
    }

    /// The labeled keys this API accepts (REQ-SEC-014); the daemon swaps them on a reload.
    pub fn key_store(mut self, keys: std::sync::Arc<keys::KeyStore>) -> Self {
        self.keys = keys;
        self
    }

    /// Build `/v1/status` from daemon state (the daemon calls this; the TUI-era path does not).
    pub fn status_source(mut self, src: std::sync::Arc<dyn StatusSource>) -> Self {
        self.status_source = Some(src);
        self
    }

    /// Record every model this API loads in `models` (the runtime's reconcile reads it).
    pub fn loaded_models(mut self, models: crate::runtime::router::LoadedModels) -> Self {
        self.loaded = Some(models);
        self
    }

    /// Give up on a model load after `budget` (default `timeouts.model_load_ms`).
    pub fn load_budget(mut self, budget: std::time::Duration) -> Self {
        self.load_budget = budget;
        self
    }

    /// Wait for the managed runtime before resolving a request (see `upstream_ready`).
    pub fn upstream_ready(mut self, rx: tokio::sync::watch::Receiver<UpstreamState>) -> Self {
        self.upstream_ready = Some(rx);
        self
    }

    /// Whether a request may carry the key to the runtime now: in managed mode only while the
    /// listener on its port is shown to be its own (REQ-SEC-009).
    fn upstream_up(&self) -> bool {
        self.upstream_ready
            .as_ref()
            .is_none_or(|rx| *rx.borrow() == UpstreamState::Up)
    }

    /// `None`: an external runtime, whose state is not followed.
    fn upstream_state(&self) -> Option<UpstreamState> {
        self.upstream_ready.as_ref().map(|rx| *rx.borrow())
    }

    /// The runtime is `Down` because it waits for a request to start it (REQ-DMN-012/AC1).
    pub(crate) fn starts_on_request(&self) -> bool {
        self.instances.as_ref().is_some_and(|i| i.awaits_request())
    }

    /// Wait while the runtime is `Starting`; what it is then is for the caller to look at.
    /// `Err` when it still starts at `deadline`.
    async fn wait_while_starting(&self, deadline: tokio::time::Instant) -> Result<(), String> {
        let Some(rx) = &self.upstream_ready else {
            return Ok(());
        };
        let mut rx = rx.clone();
        let started = rx.wait_for(|s| *s != UpstreamState::Starting);
        match tokio::time::timeout_at(deadline, started).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(NOT_RUNNING.into()),
            Err(_) => Err(format!(
                "RUNTIME_UNHEALTHY: the runtime did not become healthy within {} ms",
                crate::config::MODEL_LOAD_MS
            )),
        }
    }

    fn infer_endpoint(&self) -> String {
        format!("{}/v1", self.router_base)
    }

    async fn log(&self, line: impl Into<String>) {
        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = self.tx.send(Event::LogLine(line.into())).await;
    }
}
