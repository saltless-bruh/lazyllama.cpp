//! What the daemon knows about its helpers (REQ-RT-023/AC1): the live state of each, for
//! `/v1/status.helpers`; where a ready one listens, with its key; and the stop of all of them.
//! Nothing here takes a lock of the main runtime.
use crate::config::{self, ConfigV2, HelperRole};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;

/// How long a helper may take, and how long to wait before the next try.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub load_budget: Duration,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            load_budget: Duration::from_millis(config::MODEL_LOAD_MS),
            backoff_initial: Duration::from_millis(config::RECOVERY_BACKOFF_INITIAL_MS),
            backoff_max: Duration::from_millis(config::RECOVERY_BACKOFF_MAX_MS),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HelperState {
    Starting,
    Ready,
    Restarting,
    Unavailable,
    Stopped,
}

/// One entry of `/v1/status.helpers`. It carries no host path and no key.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HelperStatus {
    pub role: HelperRole,
    pub state: HelperState,
    /// The guard of the helper's process tree: the process that the daemon signals.
    pub pid: Option<u32>,
    pub port: u16,
    pub health: Option<String>,
    pub restarts: u32,
    pub reason: Option<String>,
}

impl HelperStatus {
    /// No process: what was measured of one does not stand any more.
    pub(super) fn without_process(&mut self, state: HelperState, reason: Option<String>) {
        self.state = state;
        self.reason = reason;
        self.pid = None;
        self.health = None;
    }
}

/// Where a ready helper listens and the key it asks for. Not `Debug`: the key is a secret.
#[derive(Clone)]
pub struct HelperEndpoint {
    pub role: HelperRole,
    pub port: u16,
    pub key: String,
}

struct Entry {
    status: HelperStatus,
    key: String,
    key_file: PathBuf,
}

pub struct HelperBoard {
    entries: Mutex<BTreeMap<String, Entry>>,
    stop: watch::Sender<bool>,
    /// Helper process trees that are not confirmed gone.
    live: watch::Sender<usize>,
}

/// Counts one helper process tree as alive until it is dropped.
pub(super) struct LiveTree<'a>(&'a watch::Sender<usize>);

impl Drop for LiveTree<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

impl Default for HelperBoard {
    fn default() -> Self {
        HelperBoard {
            entries: Mutex::default(),
            stop: watch::channel(false).0,
            live: watch::channel(0).0,
        }
    }
}

impl HelperBoard {
    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Take every configured helper, before any of them is looked at.
    pub(super) fn register(&self, cfg: &ConfigV2, keys: BTreeMap<String, (String, PathBuf)>) {
        let mut entries = self.entries();
        for (id, (key, key_file)) in keys {
            let Some(def) = cfg.helpers.get(&id) else {
                continue;
            };
            let status = HelperStatus {
                role: def.role,
                state: HelperState::Starting,
                pid: None,
                port: def.port,
                health: None,
                restarts: 0,
                reason: Some("looking at its runtime".into()),
            };
            let entry = Entry {
                status,
                key,
                key_file,
            };
            entries.insert(id, entry);
        }
    }

    pub(super) fn set(&self, id: &str, change: impl FnOnce(&mut HelperStatus)) {
        if let Some(e) = self.entries().get_mut(id) {
            change(&mut e.status);
        }
    }

    pub fn get(&self, id: &str) -> Option<HelperStatus> {
        self.entries().get(id).map(|e| e.status.clone())
    }

    /// The `helpers` field of `/v1/status`; `None` when this daemon runs no helper.
    pub fn status_field(&self) -> Option<(String, serde_json::Value)> {
        let entries = self.entries();
        let all: BTreeMap<&String, &HelperStatus> =
            entries.iter().map(|(id, e)| (id, &e.status)).collect();
        (!all.is_empty()).then(|| ("helpers".into(), serde_json::json!(all)))
    }

    /// Where `id` answers, only while it is ready (the helper routes, REQ-PRX-021).
    pub fn ready_endpoint(&self, id: &str) -> Option<HelperEndpoint> {
        let entries = self.entries();
        let e = entries.get(id)?;
        (e.status.state == HelperState::Ready).then(|| HelperEndpoint {
            role: e.status.role,
            port: e.status.port,
            key: e.key.clone(),
        })
    }

    pub(super) fn stop_signal(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    pub(super) fn live_tree(&self) -> LiveTree<'_> {
        self.live.send_modify(|n| *n += 1);
        LiveTree(&self.live)
    }

    /// The daemon ends: every helper is stopped, and no new one is started. Returns once their
    /// trees are gone and their key files removed.
    pub async fn stop_all(&self) {
        self.stop.send_replace(true);
        let mut live = self.live.subscribe();
        // ignored: Err means the sender is gone, and `self` holds it
        let _ = live.wait_for(|n| *n == 0).await;
        for e in self.entries().values_mut() {
            e.status.without_process(HelperState::Stopped, None);
            // ignored: the file may already be gone; nothing else can be done at exit
            let _ = std::fs::remove_file(&e.key_file);
        }
    }
}
