//! The runtime backend interface (REQ-RT-001): what the runtime manager needs from a kind of
//! runtime. The manager probes, identifies and validates through it. A probe is kept by the
//! manager (`facts.rs`), not by the backend, so each call here reads the files again.
use super::capability::{CapabilitySet, ProbeError, UnknownCapability};
use super::env::EffectiveEnv;
use super::fingerprint::Fingerprint;
use super::launch::LaunchSpec;
use super::resolved::ResolvedArgs;
use super::validate::{CapabilityError, ServeMode};
use crate::config::{Profile, RuntimeDef};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::{Duration, SystemTime};
use tokio::sync::watch;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why a start did not happen.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(
        "RUNTIME_START_FAILED: port {port} is held by {holder}; stop it first (for example llama-router.service)"
    )]
    PortHeld { port: u16, holder: String },
    #[error("RUNTIME_START_FAILED: cannot start the runtime guard: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("RUNTIME_START_FAILED: {0}")]
    Unit(String),
    /// The profile asks for something the probed runtime cannot do: nothing is started
    /// (REQ-RT-008/AC2).
    #[error("{0}")]
    Capability(#[from] super::validate::CapabilityError),
    /// The previous main tree did not stop, so no second one is started beside it.
    #[error(
        "RUNTIME_START_FAILED: the previous runtime did not stop ({0}); not starting a second one"
    )]
    PreviousTreeAlive(#[from] StopError),
}

/// Why the capabilities of a runtime are not known.
#[derive(Debug, thiserror::Error)]
pub enum CapabilityProbeError {
    #[error(transparent)]
    Probe(#[from] ProbeError),
    /// `capability_overrides` names something that is no capability.
    #[error(transparent)]
    Override(#[from] UnknownCapability),
}

#[derive(Debug, thiserror::Error)]
pub enum StopError {
    #[error("runtime guard {pid} did not exit within {budget:?}")]
    Timeout { pid: u32, budget: Duration },
}

/// Alive and `GET /health` answers OK within `timeouts.health_probe_ms` (REQ-RT-016/AC1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Unhealthy(String),
}

/// One running runtime tree: the guard process, which owns the runtime and its workers.
#[derive(Debug, Clone)]
pub struct Running {
    pid: u32,
    port: u16,
    started_at: SystemTime,
    /// `None` while the guard runs; how it ended afterwards.
    exit: watch::Receiver<Option<String>>,
}

impl Running {
    pub(super) fn new(pid: u32, port: u16, exit: watch::Receiver<Option<String>>) -> Self {
        Self {
            pid,
            port,
            started_at: SystemTime::now(),
            exit,
        }
    }

    /// The guard's PID: the one the daemon signals (INV-09).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn started_at(&self) -> SystemTime {
        self.started_at
    }

    /// How the guard ended, if it did.
    pub fn exited(&self) -> Option<String> {
        self.exit.borrow().clone()
    }

    /// Wait until the guard ends; returns how.
    pub async fn wait_exit(&self) -> String {
        let mut rx = self.exit.clone();
        match rx.wait_for(Option::is_some).await {
            Ok(v) => v.clone().unwrap_or_default(),
            Err(_) => "its waiter ended".into(),
        }
    }
}

pub trait Backend: Send + Sync {
    fn id(&self) -> &str;
    fn executable(&self) -> &Path;
    /// This backend for another server file, when the config moved it. `None`: it cannot, and
    /// keeps the file it was made with.
    fn rebound(&self, _executable: &Path) -> Option<std::sync::Arc<dyn Backend>> {
        None
    }
    /// What the server file can do when run with `env`: its probe, then the
    /// `capability_overrides` of `def` (REQ-RT-003).
    fn capabilities<'a>(
        &'a self,
        env: &'a EffectiveEnv,
        def: Option<&'a RuntimeDef>,
    ) -> BoxFuture<'a, Result<CapabilitySet, CapabilityProbeError>>;
    /// Which build the server file is, with `caps` as probed (REQ-RT-006).
    fn fingerprint<'a>(
        &'a self,
        def: &'a RuntimeDef,
        caps: &'a CapabilitySet,
    ) -> BoxFuture<'a, Fingerprint>;
    /// The arguments of `p` on a runtime with `caps`, or why it cannot take them (REQ-RT-008).
    fn validate_profile(
        &self,
        p: &Profile,
        def: Option<&RuntimeDef>,
        caps: &CapabilitySet,
        mode: ServeMode,
    ) -> Result<ResolvedArgs, CapabilityError>;
    /// Spawn the runtime with `spec` under its own guard and process group.
    fn start<'a>(&'a self, spec: &'a LaunchSpec) -> BoxFuture<'a, Result<Running, StartError>>;
    /// End the tree: SIGTERM the guard, which ends the group and kills what is left.
    fn stop<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Result<(), StopError>>;
    fn health<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Health>;
}
