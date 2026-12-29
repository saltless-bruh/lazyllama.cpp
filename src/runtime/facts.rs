//! What each configured runtime is: its probed capabilities and its fingerprint, kept per
//! runtime so `runtime list` and a switch can read a runtime that is not the running one. The
//! entry carries a stamp of the server file, so a rebuilt binary is probed again and a large
//! one is not hashed on every call (REQ-RT-006, REQ-RT-003).
use super::backend::StartError;
use super::capability::CapabilitySet;
use super::capability_probe::build_libs;
use super::fingerprint::Fingerprint;
use super::fingerprint_git::head_now;
use super::instances::Instances;
use crate::config::RuntimeDef;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

/// Size and modification time of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp(PathBuf, u64, Option<SystemTime>);

fn file_stamp(file: PathBuf) -> Option<FileStamp> {
    let m = std::fs::metadata(&file).ok()?;
    Some(FileStamp(file, m.len(), m.modified().ok()))
}

/// What a probe and its fingerprint depended on: the server file, its shared libraries and
/// the settings of the runtime that a reload can change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stamp {
    server: FileStamp,
    libs: Vec<FileStamp>,
    overrides: BTreeMap<String, bool>,
    env: BTreeMap<String, String>,
    root: Option<PathBuf>,
    repository: Option<String>,
    branch: Option<String>,
    /// What the git tree of `root` says now: a moved `HEAD` changes the fingerprint.
    head: (Option<String>, Option<String>),
}

impl Stamp {
    fn of(def: &RuntimeDef) -> Option<Stamp> {
        let mut libs = build_libs(&def.server).ok()?;
        libs.sort();
        Some(Stamp {
            server: file_stamp(def.server.clone())?,
            libs: libs.into_iter().filter_map(file_stamp).collect(),
            overrides: def.capability_overrides.clone(),
            env: def.env.clone(),
            root: def.root.clone(),
            repository: def.repository.clone(),
            branch: def.branch.clone(),
            head: head_now(def.root.as_deref()),
        })
    }
}

#[derive(Debug, Clone)]
struct Probed {
    stamp: Stamp,
    caps: CapabilitySet,
    fingerprint: Fingerprint,
}

/// A runtime as last probed.
#[derive(Debug, Clone)]
pub struct RuntimeFacts {
    pub caps: CapabilitySet,
    pub fingerprint: Fingerprint,
}

/// The last probe of each runtime, valid while its files and settings are unchanged.
#[derive(Debug, Default)]
pub(super) struct FactsCache(Mutex<BTreeMap<String, Probed>>, Mutex<Option<String>>);

impl FactsCache {
    pub(super) fn get(&self, runtime: &str, def: &RuntimeDef) -> Option<RuntimeFacts> {
        let stamp = Stamp::of(def)?;
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(runtime)
            .filter(|p| p.stamp == stamp)
            .map(|p| RuntimeFacts {
                caps: p.caps.clone(),
                fingerprint: p.fingerprint.clone(),
            })
    }

    pub(super) fn put(
        &self,
        runtime: &str,
        def: &RuntimeDef,
        caps: &CapabilitySet,
        fingerprint: &Fingerprint,
    ) {
        let Some(stamp) = Stamp::of(def) else {
            return; // the file is gone: nothing worth keeping
        };
        self.0.lock().unwrap_or_else(|p| p.into_inner()).insert(
            runtime.to_string(),
            Probed {
                stamp,
                caps: caps.clone(),
                fingerprint: fingerprint.clone(),
            },
        );
    }
}

impl FactsCache {
    /// The next start of `runtime` takes the probe that is kept now, and runs none of its own.
    pub(super) fn hand_to_next_start(&self, runtime: &str) {
        *self.1.lock().unwrap_or_else(|p| p.into_inner()) = Some(runtime.to_string());
    }

    /// The probe that was handed to a start of `runtime`, once, while it is still valid.
    pub(super) fn take_handed(&self, runtime: &str, def: &RuntimeDef) -> Option<RuntimeFacts> {
        let mut handed = self.1.lock().unwrap_or_else(|p| p.into_inner());
        handed.take_if(|h| h == runtime)?;
        self.get(runtime, def)
    }
}

impl Instances {
    /// Keep what a probe found. Called by every probe, so a start refreshes the entry too.
    pub(super) fn remember_facts(
        &self,
        runtime: &str,
        caps: &CapabilitySet,
        fingerprint: &Fingerprint,
    ) {
        if let Some(def) = self.config().runtimes.get(runtime) {
            self.facts.put(runtime, def, caps, fingerprint);
        }
    }

    /// The capabilities and the fingerprint of `runtime`. A stored entry is used while the
    /// server file is the one that was probed; otherwise the runtime is probed now, with the
    /// env it would run with. `Err` says why a runtime cannot be probed (INV-18).
    pub async fn runtime_facts(&self, runtime: &str) -> Result<RuntimeFacts, StartError> {
        let cfg = self.config();
        let def = cfg
            .runtimes
            .get(runtime)
            .ok_or_else(|| StartError::Unit(format!("unknown runtime {runtime:?}")))?;
        if let Some(known) = self.facts.get(runtime, def) {
            return Ok(known);
        }
        let backend = self.backend_of(runtime)?;
        let (env, _) = self.env_of(&cfg, runtime, None)?;
        let (caps, fingerprint) = self.capabilities(backend.as_ref(), &env, &cfg).await?;
        // the board answers for the process that runs, so a probe must not replace that
        if self.live(runtime).is_none() {
            self.shared.capabilities.publish(runtime, caps.clone());
        }
        let fingerprint =
            fingerprint.ok_or_else(|| StartError::Unit(format!("unknown runtime {runtime:?}")))?;
        Ok(RuntimeFacts { caps, fingerprint })
    }
}
