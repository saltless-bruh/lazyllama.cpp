//! The `runtime` object of `/v1/status` (REQ-PRX-015/AC1): filled from facts the daemon
//! already holds. Status never starts a probe; what is not known is `null` with a reason.
use crate::config::HASH_PREFIX_CHARS;
use crate::runtime::external::External;
use crate::runtime::fingerprint::Fingerprint;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock, RwLock};

const NOT_STARTED: &str = "no runtime has been started yet";

#[derive(Default)]
pub struct RuntimeIdentity {
    /// Managed mode: the fingerprint of the unit that started last.
    started: RwLock<Option<Fingerprint>>,
    /// External mode: the configured binary and its probe cache.
    external: OnceLock<Arc<External>>,
}

impl RuntimeIdentity {
    pub fn started(&self, fingerprint: Option<Fingerprint>) {
        *self.started.write().unwrap_or_else(|p| p.into_inner()) = fingerprint;
    }

    pub fn follow(&self, external: Arc<External>) {
        // ignored: the mode is decided once per daemon, so there is no second one
        let _ = self.external.set(external);
    }

    pub fn status(&self, mode: &str, health: Option<String>) -> Value {
        let external = self.external.get();
        let known = match external {
            Some(e) => e.cached_fingerprint(),
            None => self
                .started
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
                .ok_or(NOT_STARTED),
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
        let unknown: Vec<&str> = [&f.commit, &f.server_sha256]
            .into_iter()
            .filter(|s| s.value.is_none())
            .map(|s| s.source.as_str())
            .collect();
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
        }
        v
    }
}
