//! What the running main instance was started with (REQ-RT-006, REQ-RT-020/AC1): its
//! executable, capabilities and fingerprint. Work on the live process uses these; the config
//! may name another build by then.
use super::backend::{Backend, Running, StartError};
use super::capability::CapabilitySet;
use super::facts::RuntimeFacts;
use super::fingerprint::Fingerprint;
use super::instances::Instances;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The identity of one start. It stays after the process ended: a restart compares with it.
#[derive(Debug, Clone)]
pub struct Pinned {
    pub runtime: String,
    pub executable: PathBuf,
    pub caps: CapabilitySet,
    pub fingerprint: Option<Fingerprint>,
    pub running: Running,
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
    /// The last start, also after it stopped.
    pub(super) fn ran(&self) -> Option<Arc<Pinned>> {
        self.ran.lock().unwrap_or_else(|p| p.into_inner()).clone()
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
