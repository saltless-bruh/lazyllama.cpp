//! The runtime instances (REQ-RT-020): one main instance, identified by its resident unit
//! (runtime id, effective-env hash, profile id). At most one main process tree is alive: a
//! start with another unit ends the old tree first. The main instance keeps feeding the
//! proxy's `UpstreamState`, the `Shared` daemon state and the log ring, as P3's `Managed` did.
use super::backend::{Backend, Running, StartError, StopError};
use super::fingerprint::Fingerprint;
use super::launch::LaunchSpec;
use super::logs::{LOG_RING_LINES, LogRing};
use super::router::LoadedModels;
use crate::config::ConfigV2;
use crate::daemon::server::Shared;
use crate::daemon::state::{DaemonState, Input};
use crate::proxy::{InFlight, UpstreamState};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use tokio::sync::{Mutex, watch};

/// What the daemon runs as the main instance (REQ-RT-020/AC1). `profile` is `None` while the
/// runtime runs with no profile of its own (router mode before a model is loaded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResidentUnit {
    pub runtime: String,
    pub env_hash: [u8; 32],
    pub profile: Option<String>,
}

/// Where the main instance listens and how it is guarded.
pub struct MainCfg {
    pub port: u16,
    /// The operator's own preset file (legacy config); passed on, never written. `None`: the
    /// preset is generated from the profiles into `state_dir` (DEC-04).
    pub router_ini: Option<String>,
    /// `$XDG_STATE_HOME/lazyllama`: where generated presets go (REQ-RT-018/AC2).
    pub state_dir: PathBuf,
    /// 0600 file holding `api_key`, passed to the runtime.
    pub key_file: PathBuf,
    pub api_key: String,
}

/// How a model is loaded or unloaded (REQ-RT-017): the runtime's `model_load_api` when it has
/// one (T4.7 will pick it from the probed capabilities), else a warm request and a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadPath {
    NativeApi,
    WarmRequest,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("the main instance is not running")]
    NotRunning,
    #[error("{0}")]
    Request(String),
    #[error("the runtime answered {status}: {body}")]
    Status { status: u16, body: String },
    #[error(transparent)]
    Restart(#[from] StartError),
    #[error(transparent)]
    Stop(#[from] StopError),
}

pub(super) struct MainInstance {
    pub(super) unit: ResidentUnit,
    pub(super) running: Running,
    /// Set before the daemon ends the tree on purpose, so the exit is not reported as a crash.
    pub(super) stopping: Arc<AtomicBool>,
    /// The resolved hash of the profile that was last applied to this process (`profile
    /// apply`), so applying the same thing again is a no-op. `None` after a plain start.
    pub(super) applied: Option<String>,
}

pub struct Instances {
    /// The config profiles are read from; a config reload swaps it (`set_config`).
    cfg: StdRwLock<Arc<ConfigV2>>,
    pub(super) backends: BTreeMap<String, Arc<dyn Backend>>,
    pub(super) daemon_env: Vec<(String, String)>,
    pub(super) main_cfg: MainCfg,
    pub(super) shared: Arc<Shared>,
    pub(super) main: Mutex<Option<MainInstance>>,
    pub(super) ready: watch::Sender<UpstreamState>,
    pub(super) ring: LogRing,
    pub(super) warned: StdMutex<BTreeSet<String>>,
    /// The unit that started last, and the fingerprint of its runtime computed at that start
    /// (REQ-RT-007/AC1). Both change together, only when a start has succeeded.
    pub(super) last_unit: StdMutex<Option<(ResidentUnit, Option<Fingerprint>)>>,
    /// The models the daemon itself loaded (REQ-RT-022/AC3); any other loaded model is foreign.
    pub(super) loaded_by_us: LoadedModels,
    /// Set at each start: the models the runtime holds at its first health answer are its own.
    pub(super) baseline_pending: AtomicBool,
    pub(super) http: reqwest::Client,
    /// Held while the main tree is started or stopped, and by a validation for as long as its
    /// scratch runtime may live: one runtime tree at a time (REQ-RT-020/AC1). Taken before the
    /// `main` slot, and after the ensure lock.
    pub(super) tree: Arc<Mutex<()>>,
    /// One lock for the proxy's ensures and the switch (DEC-03); the proxy shares it.
    ensure_lock: Arc<Mutex<()>>,
    /// Streams of the main runtime; a switch waits for them (REQ-RT-010/AC1).
    in_flight: Arc<InFlight>,
    /// Counts operator stops: a switch that was waiting when one happens is cancelled.
    stops: watch::Sender<u64>,
    /// What the last start ran with (`pinned.rs`).
    pub(super) ran: StdMutex<Option<Arc<super::pinned::Pinned>>>,
    /// The scratch runtime of a validation, from its start to its confirmed end.
    pub(super) scratch: StdMutex<Option<Running>>,
    /// The fingerprint and capabilities of each runtime as last probed, with a stamp of its
    /// server file, so `runtime list` does not hash a large binary on every call.
    pub(super) facts: super::facts::FactsCache,
}

impl Instances {
    pub fn new(
        cfg: ConfigV2,
        backends: BTreeMap<String, Arc<dyn Backend>>,
        daemon_env: Vec<(String, String)>,
        main_cfg: MainCfg,
        shared: Arc<Shared>,
    ) -> Result<Arc<Instances>, reqwest::Error> {
        Ok(Arc::new(Instances {
            cfg: StdRwLock::new(Arc::new(cfg)),
            backends,
            daemon_env,
            main_cfg,
            shared,
            main: Mutex::new(None),
            // Managed mode starts the runtime right after the listeners: requests wait for it.
            ready: watch::channel(UpstreamState::Starting).0,
            ring: LogRing::with_capacity(LOG_RING_LINES),
            warned: StdMutex::new(BTreeSet::new()),
            last_unit: StdMutex::new(None),
            loaded_by_us: LoadedModels::default(),
            baseline_pending: AtomicBool::new(false),
            http: super::health::loopback_client()?,
            tree: Arc::default(),
            ensure_lock: Arc::new(Mutex::new(())),
            in_flight: InFlight::new(),
            stops: watch::channel(0).0,
            ran: StdMutex::new(None),
            scratch: StdMutex::new(None),
            facts: Default::default(),
        }))
    }

    /// The config the instances run from.
    pub fn config(&self) -> Arc<ConfigV2> {
        self.cfg.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Take the reloaded config: profiles apply at once, runtimes need a restart of the daemon.
    pub fn set_config(&self, cfg: Arc<ConfigV2>) {
        *self.cfg.write().unwrap_or_else(|p| p.into_inner()) = cfg;
    }

    /// Fires at the next operator stop.
    pub(super) fn stop_signal(&self) -> watch::Receiver<u64> {
        self.stops.subscribe()
    }

    /// The operator stops the runtime: every pending switch gives up.
    pub fn cancel_switches(&self) {
        self.stops.send_modify(|n| *n += 1);
    }

    pub fn ensure_lock(&self) -> Arc<Mutex<()>> {
        self.ensure_lock.clone()
    }

    pub fn in_flight(&self) -> Arc<InFlight> {
        self.in_flight.clone()
    }

    /// The proxy waits on this: `Up` while the runtime answers `/health`.
    pub fn ready_rx(&self) -> watch::Receiver<UpstreamState> {
        self.ready.subscribe()
    }

    /// The models the daemon loaded; the proxy and the hot-swap record theirs here.
    pub fn loaded_models(&self) -> LoadedModels {
        self.loaded_by_us.clone()
    }

    /// A start that did not happen: CRASHED from STARTING (after a manual start), else DEGRADED.
    fn start_failed(&self, msg: &str) {
        self.shared.log(format!("runtime: {msg}"));
        *self
            .shared
            .runtime_health
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(format!("unhealthy: {msg}"));
        self.ready.send_replace(UpstreamState::Down);
        self.shared
            .apply(if self.shared.state() == DaemonState::Starting {
                Input::Crash
            } else {
                Input::Degrade
            });
    }

    /// Start `unit` as the main instance. The same unit already running keeps its process; a
    /// different unit ends the old tree first. Returns the guard's PID.
    pub async fn start_main(self: &Arc<Self>, unit: ResidentUnit) -> Result<u32, StartError> {
        let _tree = self.tree.lock().await;
        let mut slot = self.main.lock().await;
        if let Some(m) = slot.as_ref()
            && m.running.exited().is_none()
            && !m.stopping.load(Ordering::SeqCst)
            && m.unit == unit
        {
            return Ok(m.running.pid());
        }
        self.replace_locked(&mut slot, unit, None).await
    }

    /// End the main instance, then start `unit`: a new process even for the same unit. The
    /// build stays the one that runs: this is not an operator's start.
    pub async fn restart_main(self: &Arc<Self>, unit: ResidentUnit) -> Result<u32, StartError> {
        let _tree = self.tree.lock().await;
        let mut slot = self.main.lock().await;
        let live = self.live(&unit.runtime);
        let executable = live.as_ref().map(|p| p.executable.as_path());
        self.replace_locked(&mut slot, unit, executable).await
    }

    /// `restart_main` for a switch: `None` when a stop came first. Checked under the slot lock,
    /// which the stop takes afterwards, so nothing starts behind a stop.
    pub(super) async fn restart_unless(
        self: &Arc<Self>,
        unit: ResidentUnit,
        stop: &watch::Receiver<u64>,
    ) -> Result<Option<u32>, StartError> {
        let _tree = self.tree.lock().await;
        self.restart_held(unit, stop, None).await
    }

    /// `restart_unless` for a caller that holds `tree`.
    pub(super) async fn restart_held(
        self: &Arc<Self>,
        unit: ResidentUnit,
        stop: &watch::Receiver<u64>,
        executable: Option<&Path>,
    ) -> Result<Option<u32>, StartError> {
        let mut slot = self.main.lock().await;
        if stop.has_changed().unwrap_or(true) {
            return Ok(None);
        }
        self.replace_locked(&mut slot, unit, executable)
            .await
            .map(Some)
    }

    /// Returns once the main tree is gone, and a scratch runtime that a stop cancelled too.
    pub async fn stop_main(&self) -> Result<(), StopError> {
        let _tree = self.tree.lock().await;
        self.stop_held().await
    }

    /// `stop_main` for a caller that holds `tree`.
    pub(super) async fn stop_held(&self) -> Result<(), StopError> {
        let mut slot = self.main.lock().await;
        self.end_locked(&mut slot).await
    }

    /// End what runs in `slot` and start `unit`, both under one reading of the config taken
    /// before anything is stopped: a reload during the drain cannot turn the stop into a refusal.
    async fn replace_locked(
        self: &Arc<Self>,
        slot: &mut Option<MainInstance>,
        unit: ResidentUnit,
        executable: Option<&Path>,
    ) -> Result<u32, StartError> {
        self.refuse_beside_scratch()?;
        let cfg = self.config();
        let (env, hash) = self.env_of(&cfg, &unit.runtime, unit.profile.as_deref())?;
        if hash != unit.env_hash {
            let msg =
                "the unit's env hash does not match the config; build the unit again".to_string();
            if slot.is_none() {
                self.start_failed(&msg);
            }
            return Err(StartError::Unit(msg));
        }
        self.end_locked(slot).await?;
        self.spawn_locked(slot, unit, env, &cfg, executable).await
    }

    async fn spawn_locked(
        self: &Arc<Self>,
        slot: &mut Option<MainInstance>,
        unit: ResidentUnit,
        env: super::env::EffectiveEnv,
        cfg: &ConfigV2,
        executable: Option<&Path>,
    ) -> Result<u32, StartError> {
        let backend = self
            .backend_at(&unit.runtime, executable)
            .ok_or_else(|| StartError::Unit(format!("unknown runtime {:?}", unit.runtime)))?;
        if self.shared.state() == DaemonState::Crashed {
            self.shared.apply(Input::ManualStart);
        }
        let port = self.main_cfg.port;
        if let Err(holder) = super::health::port_free(port).await {
            let err = StartError::PortHeld {
                port,
                holder: holder.map_or_else(|| "an unknown process".into(), |p| format!("pid {p}")),
            };
            self.start_failed(&err.to_string());
            return Err(err);
        }
        let planned = self.plan_argv(&unit, &env, cfg, backend.executable()).await;
        let (argv, caps, fingerprint) = match planned {
            Ok(a) => a,
            Err(e) => {
                self.start_failed(&e.to_string());
                return Err(e);
            }
        };
        let spec = LaunchSpec {
            argv,
            env,
            port,
            log_tag: "runtime".into(),
            on_line: self.line_sink(),
        };
        let running = match backend.start(&spec).await {
            Ok(r) => r,
            Err(e) => {
                self.start_failed(&e.to_string());
                return Err(e);
            }
        };
        let pid = running.pid();
        let stopping = Arc::new(AtomicBool::new(false));
        self.ready.send_replace(UpstreamState::Starting);
        self.baseline_pending.store(true, Ordering::SeqCst);
        self.shared.identity.started(
            &unit.runtime,
            backend.executable(),
            fingerprint.clone(),
            running.clone(),
        );
        self.pin(super::pinned::Pinned {
            runtime: unit.runtime.clone(),
            executable: backend.executable().to_path_buf(),
            caps,
            fingerprint: fingerprint.clone(),
            running: running.clone(),
        });
        *self.last_unit.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((unit.clone(), fingerprint));
        self.watch(&backend, &running, &stopping);
        self.shared.log(format!(
            "runtime: started (guard pid {pid}) on 127.0.0.1:{port} as {}",
            unit.runtime
        ));
        *slot = Some(MainInstance {
            unit,
            running,
            stopping,
            applied: None,
        });
        Ok(pid)
    }

    /// Ends the tree in `slot` (if any) through its backend. The slot is cleared only once the
    /// tree is confirmed gone: when the stop times out the handle stays, so the daemon keeps
    /// tracking the exact PID and no second tree can start beside it (REQ-RT-020/AC1, INV-09).
    async fn end_locked(&self, slot: &mut Option<MainInstance>) -> Result<(), StopError> {
        let Some(m) = slot.as_ref() else {
            return Ok(());
        };
        m.stopping.store(true, Ordering::SeqCst);
        self.loaded_by_us.clear();
        let result = match self.backend(&m.unit.runtime) {
            Some(b) => b.stop(&m.running).await,
            None => Ok(()),
        };
        let note = match &result {
            Ok(()) => {
                *slot = None;
                "stopped".to_string()
            }
            Err(e) => format!("stop failed: {e}"),
        };
        if result.is_err() {
            self.shared.log(format!("runtime: {note}"));
        }
        *self
            .shared
            .runtime_health
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(note);
        // A stopped runtime serves nothing: not READY (Appendix E: runtime unhealthy → DEGRADED).
        if self.shared.state() == DaemonState::Ready {
            self.shared.apply(Input::Degrade);
        }
        result
    }
}
