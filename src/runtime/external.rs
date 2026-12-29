//! External mode (REQ-RT-019, design 6.5): systemd owns the runtime and the daemon spawns
//! nothing. Capabilities and fingerprint are those of the configured binary, probed on first
//! need with the bounded `--help`/`--version` run, never at start. Nothing here is published
//! to the capability board: availability is not judged by a file the unit may not run.
use super::capability;
use super::facts::{FactsCache, RuntimeFacts};
use super::fingerprint::{self, Fingerprint};
use super::resolved::effective_env;
use crate::config::{ConfigV2, HelperRole};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

/// Why a feature or a helper of managed mode is not there.
const UNAVAILABLE: &str = "unavailable: external mode";
/// Why there is nothing to probe (INV-18). The unit and its process are never asked.
pub const NO_BINARY: &str =
    "external mode: no runtime binary is configured ([runtimes.<id>] server)";
/// Binaries are configured, but the config does not say which one is meant.
pub(super) const NO_DEFAULT: &str = "external mode: more than one runtime and no daemon.default_runtime; \
     set it to say which configured binary is meant";
const NOT_PROBED: &str = "external mode: no successful probe of the configured binary yet \
     (`runtime list` runs one)";

/// The default runtime, or why there is none (INV-18).
pub fn configured(cfg: &ConfigV2) -> Result<&str, &'static str> {
    match cfg.default_runtime() {
        Some((id, _)) => Ok(id),
        None if cfg.runtimes.is_empty() => Err(NO_BINARY),
        None => Err(NO_DEFAULT),
    }
}
const MANAGED_FEATURES: [&str; 4] = [
    "runtime_switching",
    "profile_apply",
    "env_control",
    "pid_ownership",
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnavailableFeature {
    pub feature: &'static str,
    pub reason: String,
}

/// A configured helper that this mode does not start.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdleHelper {
    pub role: HelperRole,
    pub state: &'static str,
    pub reason: &'static str,
    pub pid: Option<u32>,
    pub port: u16,
}

/// What `/v1/status` says about external mode.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalReport {
    pub unavailable_features: Vec<UnavailableFeature>,
    pub helpers: BTreeMap<String, IdleHelper>,
}

pub fn report(cfg: &ConfigV2) -> ExternalReport {
    let reason = format!("{UNAVAILABLE} (systemd owns the runtime)");
    ExternalReport {
        unavailable_features: MANAGED_FEATURES
            .into_iter()
            .map(|feature| UnavailableFeature {
                feature,
                reason: reason.clone(),
            })
            .collect(),
        helpers: cfg
            .helpers
            .iter()
            .map(|(id, h)| {
                let idle = IdleHelper {
                    role: h.role,
                    state: "unavailable",
                    reason: UNAVAILABLE,
                    pid: None,
                    port: h.port,
                };
                (id.clone(), idle)
            })
            .collect(),
    }
}

/// The configured runtimes of an external-mode daemon; a config reload swaps them.
pub struct External {
    unit: String,
    config: RwLock<Arc<ConfigV2>>,
    daemon_env: Vec<(String, String)>,
    facts: FactsCache,
}

impl External {
    pub fn new(unit: String, config: ConfigV2, daemon_env: Vec<(String, String)>) -> Self {
        Self {
            unit,
            config: RwLock::new(Arc::new(config)),
            daemon_env,
            facts: FactsCache::default(),
        }
    }

    pub fn config(&self) -> Arc<ConfigV2> {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Take the reloaded config.
    pub fn set_config(&self, cfg: Arc<ConfigV2>) {
        *self.config.write().unwrap_or_else(|p| p.into_inner()) = cfg;
    }

    /// What the fingerprint is, and what it is not.
    pub fn note(&self) -> String {
        format!(
            "fingerprint and capabilities are of the configured file; the unit {} may run another",
            self.unit
        )
    }

    /// Probe `runtime` with its own hermetic env, or use the last probe of the same files.
    pub async fn facts(&self, runtime: &str) -> Result<RuntimeFacts, String> {
        let cfg = self.config();
        let def = cfg.runtimes.get(runtime).ok_or_else(|| {
            if cfg.runtimes.is_empty() {
                NO_BINARY.to_string()
            } else {
                format!("unknown runtime {runtime:?}")
            }
        })?;
        if let Some(known) = self.facts.get(runtime, def) {
            return Ok(known);
        }
        let (env, _) =
            effective_env(&cfg, &self.daemon_env, runtime, None).map_err(|e| e.to_string())?;
        let mut caps = capability::probe(
            &def.server,
            &env,
            def.bench.as_deref(),
            def.moe_trace.as_deref(),
        )
        .await
        .map_err(|e| format!("runtime {runtime:?} cannot be probed: {e}"))?;
        caps.apply_overrides(&def.capability_overrides)
            .map_err(|e| format!("runtime {runtime:?}: {e}"))?;
        let mut fingerprint = fingerprint::compute(runtime, def, caps.clone()).await;
        fingerprint.runtime_id.source = format!("config: the runtime id; {}", self.note());
        self.facts.put(runtime, def, &caps, &fingerprint);
        Ok(RuntimeFacts { caps, fingerprint })
    }

    /// Of the default runtime's `server` (REQ-RT-019/AC1); `Err` says why there is none.
    pub async fn fingerprint(&self) -> Result<Fingerprint, String> {
        let cfg = self.config();
        Ok(self.facts(configured(&cfg)?).await?.fingerprint)
    }

    /// The same from the last probe of the files as they are now. Never probes.
    pub fn cached_fingerprint(&self) -> Result<Fingerprint, &'static str> {
        let cfg = self.config();
        let id = configured(&cfg)?;
        cfg.runtimes
            .get(id)
            .and_then(|def| self.facts.get(id, def))
            .map(|f| f.fingerprint)
            .ok_or(NOT_PROBED)
    }
}
