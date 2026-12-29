//! What the running main instance was started with (REQ-RT-006, REQ-RT-020/AC1): its
//! executable, capabilities and fingerprint. Work on the live process uses these; the config
//! may name another build by then.
use super::backend::{Backend, Running, StartError};
use super::capability::{ApiCaps, CapabilitySet, probe_api};
use super::facts::RuntimeFacts;
use super::fingerprint::Fingerprint;
use super::instances::{Instances, ResidentUnit};
use super::preset;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The identity of one start. It stays after the process ended: a restart compares with it.
#[derive(Debug, Clone)]
pub struct Pinned {
    pub runtime: String,
    pub executable: PathBuf,
    /// The arguments the runtime got.
    pub argv: Vec<OsString>,
    /// The `capability_overrides` that `caps` were made with.
    pub overrides: BTreeMap<String, bool>,
    pub caps: CapabilitySet,
    pub fingerprint: Option<Fingerprint>,
    pub running: Running,
    /// What its API showed once it was healthy; unset until then. It is for reports only: no
    /// command line is made from it.
    pub api: Arc<std::sync::OnceLock<ApiCaps>>,
}

impl Pinned {
    /// Whether two fingerprints are of other bytes (the executable or a library).
    pub fn other_bytes(&self, now: Option<&Fingerprint>) -> bool {
        let of = |f: Option<&Fingerprint>| {
            f.map(|f| (f.server_sha256.value.clone(), f.libs.value.clone()))
        };
        of(self.fingerprint.as_ref()) != of(now)
    }

    /// Whether the files of this start still have the bytes that it was started from.
    pub(super) async fn intact(&self) -> bool {
        match &self.fingerprint {
            Some(f) => super::fingerprint::unchanged(f, &self.executable).await,
            None => false,
        }
    }

    /// Whether a start of `server`, probed as `now`, would run another build.
    pub fn differs(&self, server: &Path, now: Option<&Fingerprint>) -> bool {
        self.executable != server || self.other_bytes(now)
    }
}

impl Instances {
    /// Ask the healthy `running` instance what its API has (REQ-RT-003/AC1). Only while it is
    /// up and the slot's own: the request carries its key (REQ-SEC-009). A probe that finds
    /// nothing is a log line, never a failed start.
    pub(super) async fn probe_running_api(self: Arc<Self>, running: Running) {
        let Some(pin) = self.ran().filter(|p| p.running.pid() == running.pid()) else {
            return;
        };
        let Ok(port) = self.keyed_port() else {
            return;
        };
        let Ok(base) = reqwest::Url::parse(&format!("http://127.0.0.1:{port}/")) else {
            return;
        };
        let key = Some(self.main_cfg.api_key.as_str());
        let asked = self.key_gate();
        let probe = async { Ok::<_, String>(probe_api(&base, key).await) };
        let Ok(api) = asked.while_alive(probe).await else {
            return; // the instance ended: nothing was learnt of it
        };
        let said: Vec<String> = api
            .iter()
            .map(|(name, c)| {
                let have = if c.present { "yes" } else { "no" };
                let why = c.evidence.as_deref().unwrap_or("no evidence");
                format!("{name} {have} ({why})")
            })
            .chain(
                api.unknown()
                    .map(|(name, why)| format!("{name} unknown ({why})")),
            )
            .collect();
        self.shared
            .log(format!("runtime: API probe: {}", said.join("; ")));
        // ignored: one probe per start, so it is never set twice
        let _ = pin.api.set(api);
    }

    /// The last start, also after it stopped.
    pub(super) fn ran(&self) -> Option<Arc<Pinned>> {
        self.ran.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The fingerprint of the last start of `runtime`.
    pub(super) fn ran_build(&self, runtime: &str) -> Option<Fingerprint> {
        let ran = self.ran().filter(|p| p.runtime == runtime);
        ran.and_then(|p| p.fingerprint.clone())
    }

    /// What the process of `runtime` runs with, while it is alive.
    pub fn live(&self, runtime: &str) -> Option<Arc<Pinned>> {
        self.ran()
            .filter(|p| p.runtime == runtime && p.running.exited().is_none())
    }

    /// Record a start. A line says when its executable is not the one that ran before.
    pub(super) fn pin(&self, next: Pinned) {
        let mut ran = self.ran.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(last) = ran.as_ref().filter(|l| l.runtime == next.runtime)
            && last.differs(&next.executable, next.fingerprint.as_ref())
        {
            self.shared.log(format!(
                "runtime: the executable differs from the one that ran before: {} is now {}",
                last.executable.display(),
                next.executable.display()
            ));
        }
        *ran = Some(Arc::new(next));
    }

    /// The backend for `executable`, else the one for what the config names.
    pub(super) fn backend_at(
        &self,
        runtime: &str,
        executable: Option<&Path>,
    ) -> Option<Arc<dyn Backend>> {
        match executable {
            Some(e) => self.backends.get(runtime).and_then(|b| b.rebound(e)),
            None => self.backend(runtime),
        }
    }

    /// The capabilities that work on `runtime` goes by: the live process's own, else a probe.
    pub(super) async fn working_caps(&self, runtime: &str) -> Result<CapabilitySet, StartError> {
        match self.live(runtime) {
            Some(p) => Ok(p.caps.clone()),
            None => self.runtime_facts(runtime).await.map(|f| f.caps),
        }
    }

    /// Whether `runtime`, as configured and probed now, is another build than the one that was
    /// last started for it.
    pub(super) fn build_moved(&self, runtime: &str, now: &RuntimeFacts) -> bool {
        let cfg = self.config();
        let Some(def) = cfg.runtimes.get(runtime) else {
            return false;
        };
        self.ran()
            .filter(|p| p.runtime == runtime)
            .is_some_and(|p| p.differs(&def.server, Some(&now.fingerprint)))
    }

    /// Whether the process of `current` holds what a start of `next` would give it now: the
    /// env, the arguments, and the preset file that the router was last given (REQ-RT-010).
    /// `caps` are those of the configured runtime now. A process that does not run holds
    /// nothing.
    pub(super) fn holds_config(
        &self,
        current: &ResidentUnit,
        next: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<bool, StartError> {
        let Some(live) = self.live(&current.runtime) else {
            return Ok(false);
        };
        if current.env_hash != next.env_hash {
            return Ok(false);
        }
        let cfg = self.config();
        let mut ini = self.main_cfg.router_ini.clone();
        let mut same_preset = true;
        if caps.has("native_router")
            && ini.is_none()
            && let Some(text) = self.preset_text(&cfg, next, caps)?
        {
            let hex = super::env::hex(&next.env_hash);
            let file = preset::preset_path(&self.main_cfg.state_dir, &next.runtime, &hex)
                .map_err(|e| StartError::Unit(format!("cannot name the preset: {e}")))?;
            same_preset = std::fs::read_to_string(&file).is_ok_and(|held| held == text);
            ini = Some(file.to_string_lossy().into_owned());
        }
        Ok(same_preset && self.argv_for(&cfg, next, caps, ini.as_deref())? == live.argv)
    }

    /// The scratch runtime of a validation that is still alive: nothing may start beside it
    /// (REQ-RT-020/AC1).
    pub(super) fn refuse_beside_scratch(&self) -> Result<(), StartError> {
        match self.scratch() {
            Some(r) => Err(StartError::Unit(format!(
                "the scratch runtime of a validation still runs (guard pid {}); no runtime is \
                 started until it exits",
                r.pid()
            ))),
            None => Ok(()),
        }
    }

    pub(super) fn scratch(&self) -> Option<Running> {
        let held = self.scratch.lock().unwrap_or_else(|p| p.into_inner());
        held.clone().filter(|r| r.exited().is_none())
    }

    pub(super) fn hold_scratch(&self, running: Option<Running>) {
        *self.scratch.lock().unwrap_or_else(|p| p.into_inner()) = running;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::daemon::server::{HostFacts, RuntimeModeName, Shared};
    use crate::runtime::instances::MainCfg;

    /// Verifies: REQ-RT-010/AC1
    ///
    /// The process can end between the look at the slot and this comparison: what does not run
    /// holds nothing, so `runtime use` plans a start and never says that nothing changes.
    #[test]
    fn a_process_that_does_not_run_holds_no_config() {
        let text = "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/x\"\n";
        let cfg = crate::config::parse_v2(text, Path::new("c.toml"), &|_| None).unwrap();
        let host = HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 1,
            ram_total_gb: 1.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        };
        let main = MainCfg {
            port: 1,
            router_ini: None,
            state_dir: "/nonexistent".into(),
            key_file: "/nonexistent".into(),
            api_key: "k".into(),
        };
        let shared = Shared::new(host, RuntimeModeName::Managed);
        let i = Instances::new(cfg, BTreeMap::new(), Vec::new(), main, shared).unwrap();
        let unit = i.unit_for("r", None).unwrap();
        let caps = CapabilitySet::default();
        assert!(!i.holds_config(&unit, &unit, &caps).unwrap());
    }
}
