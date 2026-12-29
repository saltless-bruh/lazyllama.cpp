//! What the daemon knows about its helpers (REQ-RT-023/AC1): the live state of each, for
//! `/v1/status.helpers`; where a ready one listens, with its key; and the stop of all of them.
//! Nothing here takes a lock of the main runtime.
use super::backend::Running;
use crate::config::reload::changed_start_inputs;
use crate::config::{self, ConfigV2, HelperRole, RuntimeDef};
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

/// The `health` of a helper whose last probe passed.
pub(super) const HEALTHY: &str = "healthy";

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
    pub port: u16,
    pub key: String,
}

/// Why a request for a helper cannot be forwarded.
pub enum Unusable {
    /// No helper of the role is configured: external mode starts none.
    NoRole,
    /// No helper of the role has this ID.
    UnknownId,
    /// The helper is configured; why it takes no request now.
    NotReady(String),
}

struct Entry {
    status: HelperStatus,
    runtime: String,
    /// The runtime table that the newest process was started with.
    held: Option<RuntimeDef>,
    /// The newest process that was started; it says whether it has ended.
    running: Option<Running>,
    key: String,
    key_file: PathBuf,
}

pub struct HelperBoard {
    entries: Mutex<BTreeMap<String, Entry>>,
    stop: watch::Sender<bool>,
    /// Helper process trees that are not confirmed gone.
    live: watch::Sender<LiveTrees>,
}

#[derive(Default)]
struct LiveTrees {
    count: usize,
    /// Those that SIGKILL did not end, by helper.
    stuck: BTreeMap<String, u32>,
}

/// Counts one helper process tree as alive until it is dropped.
pub(super) struct LiveTree<'a> {
    board: &'a HelperBoard,
    id: String,
}

impl LiveTree<'_> {
    /// This tree did not end: `stop_all` reports it instead of waiting for it.
    pub(super) fn stuck(&self, pid: u32) {
        // the status first: `stop_all` returns as soon as the tree is counted as stuck
        self.board.set(&self.id, |s| {
            s.state = HelperState::Unavailable;
            s.health = None;
            s.reason = Some(format!(
                "its process tree (pid {pid}) did not end after SIGKILL; no new one is started until it ends"
            ));
        });
        self.board.live.send_modify(|l| {
            l.stuck.insert(self.id.clone(), pid);
        });
    }
}

impl Drop for LiveTree<'_> {
    fn drop(&mut self) {
        self.board.live.send_modify(|l| {
            l.count = l.count.saturating_sub(1);
            l.stuck.remove(&self.id);
        });
    }
}

impl Default for HelperBoard {
    fn default() -> Self {
        HelperBoard {
            entries: Mutex::default(),
            stop: watch::channel(false).0,
            live: watch::channel(LiveTrees::default()).0,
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
        for (id, def) in &cfg.helpers {
            // no key: it is never started, and never ready
            let (key, key_file) = keys.get(id).cloned().unwrap_or_default();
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
                runtime: def.runtime.clone(),
                held: None,
                running: None,
                key,
                key_file,
            };
            entries.insert(id.clone(), entry);
        }
    }

    pub(super) fn set(&self, id: &str, change: impl FnOnce(&mut HelperStatus)) {
        if let Some(e) = self.entries().get_mut(id) {
            change(&mut e.status);
        }
    }

    /// The process of `id` that starts now was built from this runtime table.
    pub(super) fn holds(&self, id: &str, def: Option<RuntimeDef>) {
        if let Some(e) = self.entries().get_mut(id) {
            e.held = def;
        }
    }

    /// `id` has the process `running` from now on.
    pub(super) fn runs(&self, id: &str, running: Running) {
        if let Some(e) = self.entries().get_mut(id) {
            e.running = Some(running);
        }
    }

    /// The settings that a running helper holds with another value than `now`, each with the
    /// helper's name (REQ-CFG-011/AC3).
    pub fn pending_changes(&self, now: &BTreeMap<String, RuntimeDef>) -> Vec<String> {
        let mut out = Vec::new();
        for (id, e) in self.entries().iter() {
            let held = e.held.as_ref().filter(|_| e.status.pid.is_some());
            let (Some(held), Some(now)) = (held, now.get(&e.runtime)) else {
                continue;
            };
            let server =
                (held.server != now.server).then(|| format!("runtimes.{}.server", e.runtime));
            // `preset_globals` are for the router, which a helper is not
            let inputs = changed_start_inputs(&e.runtime, held, now)
                .into_iter()
                .filter(|k| !k.ends_with(".preset_globals"));
            out.extend(
                server
                    .into_iter()
                    .chain(inputs)
                    .map(|k| format!("{k} (helper {id})")),
            );
        }
        out
    }

    /// The guard of each helper that has a process.
    pub fn pids(&self) -> Vec<(String, u32)> {
        let entries = self.entries();
        let all = entries.iter();
        all.filter_map(|(id, e)| Some((id.clone(), e.status.pid?)))
            .collect()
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

    /// Where the helper `id` of `role` answers, only while it is ready, healthy and its
    /// process has not ended (the helper routes, REQ-PRX-021). Everything is read from one
    /// look under one lock, so that what is said of a helper fits what was decided.
    pub fn endpoint(&self, role: HelperRole, id: &str) -> Result<HelperEndpoint, Unusable> {
        let entries = self.entries();
        if !entries.values().any(|e| e.status.role == role) {
            return Err(Unusable::NoRole);
        }
        let found = entries.get(id).filter(|e| e.status.role == role);
        let e = found.ok_or(Unusable::UnknownId)?;
        let status = &e.status;
        let runs = e.running.as_ref().is_some_and(|r| r.exited().is_none());
        // the supervisor has not looked yet: the state still says ready
        if status.state == HelperState::Ready && !runs {
            return Err(Unusable::NotReady("its process has ended".into()));
        }
        if status.state == HelperState::Ready && status.health.as_deref() == Some(HEALTHY) {
            return Ok(HelperEndpoint {
                port: status.port,
                key: e.key.clone(),
            });
        }
        // the state and the reason as `/v1/status` gives them: no host path and no key
        let state = serde_json::json!(status.state);
        let why = status.reason.as_deref().or(status.health.as_deref());
        Err(Unusable::NotReady(format!(
            "state {}, {}",
            state.as_str().unwrap_or("unknown"),
            why.unwrap_or("no reason known")
        )))
    }

    pub(super) fn stop_signal(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    pub(super) fn live_tree(&self, id: &str) -> LiveTree<'_> {
        self.live.send_modify(|l| l.count += 1);
        LiveTree {
            board: self,
            id: id.to_string(),
        }
    }

    /// The daemon ends: every helper is stopped, and no new one is started. Returns once their
    /// trees are gone and their key files removed. A tree that SIGKILL did not end is not
    /// waited for: it is returned, with its helper.
    pub async fn stop_all(&self) -> Vec<(String, u32)> {
        self.stop.send_replace(true);
        let mut live = self.live.subscribe();
        // ignored: Err means the sender is gone, and `self` holds it
        let _ = live.wait_for(|l| l.count == l.stuck.len()).await;
        let stuck = self.live.borrow().stuck.clone();
        for (id, e) in self.entries().iter_mut() {
            // a stuck one keeps what `LiveTree::stuck` said of it
            if !stuck.contains_key(id) {
                e.status.without_process(HelperState::Stopped, None);
            }
            // ignored: the file may already be gone; nothing else can be done at exit
            let _ = std::fs::remove_file(&e.key_file);
        }
        stuck.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn board() -> HelperBoard {
        let text = "schema_version = 2\n[runtimes.h]\ntype = \"llama.cpp\"\nserver = \"/x/a\"\n\
                    [helpers.embed]\nrole = \"embedding\"\nruntime = \"h\"\nmodel = \"/m\"\nport = 9003\n";
        let cfg = config::parse_v2(text, std::path::Path::new("c.toml"), &|_| None).unwrap();
        let board = HelperBoard::default();
        board.register(&cfg, BTreeMap::new());
        board.holds("embed", cfg.runtimes.get("h").cloned());
        board
    }

    /// Verifies: REQ-RT-023/AC5
    #[tokio::test]
    async fn stop_all_reports_a_tree_that_did_not_end() {
        let board = board();
        let tree = board.live_tree("embed");
        tree.stuck(42);
        let now = board.get("embed").unwrap();
        assert_eq!(
            now.state,
            HelperState::Unavailable,
            "outside a shutdown too"
        );
        let why = now.reason.unwrap();
        assert!(why.contains("pid 42"), "{why}");
        assert!(why.contains("until it ends"), "{why}");
        assert_eq!(board.stop_all().await, [("embed".to_string(), 42)]);
        let after = board.get("embed").unwrap();
        assert_eq!(after.state, HelperState::Unavailable);
        assert!(after.reason.unwrap().contains("pid 42"));
        drop(tree);
        assert!(board.stop_all().await.is_empty());
    }

    /// One answer from one look: a process that has ended is said to have ended, never
    /// "not ready" with a ready and healthy state.
    ///
    /// Verifies: REQ-PRX-021/AC1
    #[test]
    fn why_a_helper_is_not_usable_does_not_contradict_itself() {
        let board = board();
        let why = |board: &HelperBoard| match board.endpoint(HelperRole::Embedding, "embed") {
            Err(Unusable::NotReady(why)) => why,
            _ => panic!("usable, or not known"),
        };
        let (exit, exited) = watch::channel(None);
        board.runs("embed", Running::new(1, 9003, exited));
        board.set("embed", |s| {
            s.state = HelperState::Ready;
            s.health = Some(HEALTHY.into());
        });
        exit.send_replace(Some("exit status: 0".into()));
        assert_eq!(why(&board), "its process has ended");
        board.set("embed", |s| {
            s.without_process(HelperState::Unavailable, Some("no model".into()));
        });
        assert_eq!(why(&board), "state unavailable, no model");
        assert!(matches!(
            board.endpoint(HelperRole::Rerank, "embed"),
            Err(Unusable::NoRole)
        ));
        assert!(matches!(
            board.endpoint(HelperRole::Embedding, "nobody"),
            Err(Unusable::UnknownId)
        ));
    }

    /// Ready, then `/health` fails or the process ends: it gets no request and no key.
    ///
    /// Verifies: REQ-PRX-021/AC1
    #[test]
    fn only_a_helper_that_is_healthy_now_has_an_endpoint() {
        let board = board();
        let (exit, exited) = watch::channel(None);
        board.runs("embed", Running::new(1, 9003, exited));
        let usable = || board.endpoint(HelperRole::Embedding, "embed").is_ok();
        let health = |state, health: &str| {
            board.set("embed", |s| {
                s.state = state;
                s.health = Some(health.into());
            })
        };
        health(HelperState::Ready, "healthy");
        assert!(usable());
        health(HelperState::Ready, "unhealthy: /health returned 503");
        assert!(!usable(), "unhealthy");
        health(HelperState::Starting, "healthy");
        assert!(!usable(), "not ready");
        health(HelperState::Ready, "healthy");
        exit.send_replace(Some("exit status: 0".into()));
        assert!(!usable(), "it has ended");
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn a_running_helper_holds_server_env_and_overrides_but_no_preset_globals() {
        let board = board();
        let mut now: BTreeMap<String, RuntimeDef> = BTreeMap::new();
        let mut def = board.entries()["embed"].held.clone().unwrap();
        def.server = "/x/b".into();
        def.env.insert("A".into(), "1".into());
        now.insert("h".into(), def);
        assert!(board.pending_changes(&now).is_empty(), "no process");
        board.set("embed", |s| s.pid = Some(1));
        assert_eq!(
            board.pending_changes(&now),
            [
                "runtimes.h.server (helper embed)",
                "runtimes.h.env (helper embed)"
            ]
        );
    }
}
