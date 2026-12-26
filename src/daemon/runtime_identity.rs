//! The `runtime` object of `/v1/status` (REQ-PRX-015/AC1): filled from facts the daemon
//! already holds. Status never starts a probe; what is not known is `null` with a reason.
use crate::config::HASH_PREFIX_CHARS;
use crate::runtime::backend::Running;
use crate::runtime::external::External;
use crate::runtime::fingerprint::Fingerprint;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock, RwLock};

const NOT_STARTED: &str = "no runtime has been started yet";
const NOT_RUNNING: &str =
    "the commit and hash are of the last started runtime, which does not run now";
// `/v1/status` is inference scope: reasons here carry no host path (the admin report does).
const NO_COMMIT: &str = "commit: not read from the runtime's root git tree";
const NO_HASH: &str = "binary hash: the server file could not be hashed";
const DETAIL: &str = "`runtime list` (admin) has the detail";

#[derive(Default)]
pub struct RuntimeIdentity {
    /// Managed mode: the unit that started last, its fingerprint and its process.
    started: RwLock<Option<(Option<Fingerprint>, Running)>>,
    /// External mode: the configured binary and its probe cache.
    external: OnceLock<Arc<External>>,
}

impl RuntimeIdentity {
    pub fn started(&self, fingerprint: Option<Fingerprint>, running: Running) {
        *self.started.write().unwrap_or_else(|p| p.into_inner()) = Some((fingerprint, running));
    }

    /// The last started fingerprint, and whether its process is gone.
    fn last_started(&self) -> (Option<Fingerprint>, bool) {
        let last = self.started.read().unwrap_or_else(|p| p.into_inner());
        match last.as_ref() {
            Some((f, running)) => (f.clone(), running.exited().is_some()),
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
