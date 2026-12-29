//! The `runtime` object of `/v1/status` (REQ-PRX-015/AC1): filled from facts the daemon
//! already holds. Status never starts a probe; what is not known is `null` with a reason.
use crate::config::{HASH_PREFIX_CHARS, Profile, RuntimeDef};
use crate::runtime::backend::Running;
use crate::runtime::external::External;
use crate::runtime::fingerprint::Fingerprint;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

const NOT_STARTED: &str = "no runtime has been started yet";
const NOT_RUNNING: &str =
    "the commit and hash are of the last started runtime, which does not run now";
// `/v1/status` is inference scope: reasons here carry no host path (the admin report does).
const NO_COMMIT: &str = "commit: not read from the runtime's root git tree";
const NO_HASH: &str = "binary hash: the server file could not be hashed";
const DETAIL: &str = "`runtime list` (admin) has the detail";

/// The profiles that a process holds: as they were written into its preset (with no router, its
/// command line), and since then as its router confirmed a reread preset.
#[derive(Clone)]
pub struct HeldProfiles {
    pub profiles: BTreeMap<String, Profile>,
    /// A router's env group, which says what else it would serve; `None`: no router, so the
    /// process serves its one profile.
    pub group: Option<EnvGroup>,
}

/// What the env hash of a profile is compared with.
#[derive(Clone)]
pub struct EnvGroup {
    pub daemon_env: Vec<(String, String)>,
    pub env_hash: [u8; 32],
}

struct Started {
    runtime: String,
    executable: PathBuf,
    /// The runtime's table as this process holds it.
    def: Option<RuntimeDef>,
    /// `None`: the operator's own preset, which holds no profile of the config.
    held: Option<HeldProfiles>,
    fingerprint: Option<Fingerprint>,
    running: Running,
}

/// What the last start ran and holds.
pub struct LastStart {
    pub runtime: String,
    pub server: PathBuf,
    pub alive: bool,
    /// The runtime's table as the process holds it.
    pub def: Option<RuntimeDef>,
    pub held: Option<HeldProfiles>,
}

#[derive(Default)]
pub struct RuntimeIdentity {
    /// Managed mode: the unit that started last, its fingerprint and its process.
    started: RwLock<Option<Started>>,
    /// External mode: the configured binary and its probe cache.
    external: OnceLock<Arc<External>>,
}

impl RuntimeIdentity {
    pub fn started(
        &self,
        runtime: &str,
        executable: &Path,
        fingerprint: Option<Fingerprint>,
        running: Running,
        def: Option<RuntimeDef>,
        held: Option<HeldProfiles>,
    ) {
        *self.started.write().unwrap_or_else(|p| p.into_inner()) = Some(Started {
            runtime: runtime.into(),
            executable: executable.into(),
            def,
            held,
            fingerprint,
            running,
        });
    }

    /// The last start, read at once, so that all of it is of the same process.
    pub fn last_start(&self) -> Option<LastStart> {
        let last = self.started.read().unwrap_or_else(|p| p.into_inner());
        last.as_ref().map(|s| LastStart {
            runtime: s.runtime.clone(),
            server: s.executable.clone(),
            alive: s.running.exited().is_none(),
            def: s.def.clone(),
            held: s.held.clone(),
        })
    }

    /// The router of `runtime` took a preset with these `[*]` keys without a new start.
    pub fn preset_reread(&self, runtime: &str, globals: &BTreeMap<String, String>) {
        let mut last = self.started.write().unwrap_or_else(|p| p.into_inner());
        let held = last.as_mut().filter(|s| s.runtime == runtime);
        if let Some(def) = held.and_then(|s| s.def.as_mut()) {
            def.preset_globals = globals.clone();
        }
    }

    /// The router of `runtime` confirmed a reread preset that has `shown`, and no longer has the
    /// profiles that `gone` names.
    pub fn profiles_reread(
        &self,
        runtime: &str,
        shown: BTreeMap<String, Profile>,
        gone: impl Fn(&str) -> bool,
    ) {
        let mut last = self.started.write().unwrap_or_else(|p| p.into_inner());
        let held = last.as_mut().filter(|s| s.runtime == runtime);
        if let Some(held) = held.and_then(|s| s.held.as_mut()) {
            held.profiles.retain(|id, _| !gone(id));
            held.profiles.extend(shown);
        }
    }

    /// External mode: what runs is the unit's choice, not known here.
    pub fn is_external(&self) -> bool {
        self.external.get().is_some()
    }

    /// The last started fingerprint, and whether its process is gone.
    fn last_started(&self) -> (Option<Fingerprint>, bool) {
        let last = self.started.read().unwrap_or_else(|p| p.into_inner());
        match last.as_ref() {
            Some(s) => (s.fingerprint.clone(), s.running.exited().is_some()),
            None => (None, false),
        }
    }

    pub fn follow(&self, external: Arc<External>) {
        // ignored: the mode is decided once per daemon, so there is no second one
        let _ = self.external.set(external);
    }

    pub fn status(&self, mode: &str, health: Option<String>) -> Value {
        let external = self.external.get();
        let (known, gone) = match external {
            Some(e) => (e.cached_fingerprint(), false),
            None => {
                let (f, gone) = self.last_started();
                (f.ok_or(NOT_STARTED), gone)
            }
        };
        let mut v = json!({
            "id": "default",
            "mode": mode,
            "commit": null,
            "binary_hash_prefix": null,
            "unknown_reason": known.as_ref().err(),
            "health": health,
        });
        let Ok(f) = known else {
            return v;
        };
        let mut unknown: Vec<&str> = [
            (f.commit.value.is_none(), NO_COMMIT),
            (f.server_sha256.value.is_none(), NO_HASH),
        ]
        .into_iter()
        .filter_map(|(missing, why)| missing.then_some(why))
        .collect();
        if !unknown.is_empty() {
            unknown.push(DETAIL);
        }
        v["id"] = json!(f.runtime_id.value);
        v["commit"] = json!(f.commit.value);
        v["binary_hash_prefix"] = json!(
            f.server_sha256
                .value
                .as_ref()
                .map(|h| h.chars().take(HASH_PREFIX_CHARS).collect::<String>())
        );
        v["unknown_reason"] = json!((!unknown.is_empty()).then(|| unknown.join("; ")));
        if let Some(e) = external {
            v["note"] = json!(e.note());
        } else if gone {
            v["note"] = json!(NOT_RUNNING);
        }
        v
    }
}
