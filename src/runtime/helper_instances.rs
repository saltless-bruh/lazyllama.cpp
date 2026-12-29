//! The helper instances (REQ-RT-023, DEC-18): each configured helper is its own guarded
//! process tree on the CPU, watched and restarted by its own supervised task. A helper never
//! takes the main slot, the tree lock, the ensure lock or the in-flight counter, so nothing
//! that starts, stops or switches the main runtime reaches it.
use super::backend::{Backend, Health, Running};
use super::helper_board::{HEALTHY, HelperState, HelperStatus, Timing};
use super::helper_launch::refusal;
use super::helper_prepare::Retry;
use super::helper_tree;
use super::instances::Instances;
use super::launch::{LaunchSpec, LineSink};
use crate::config::{self, ConfigV2, HelperDef};
use crate::daemon::tasks::{Backoff, supervise_with};
use crate::daemon::token;
use crate::error::ErrorCode;
use crate::events::Event;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// One helper as the daemon start read it: a changed config waits for a restart.
pub(super) struct Helper {
    pub(super) inst: Arc<Instances>,
    pub(super) id: String,
    pub(super) def: HelperDef,
    pub(super) key_file: PathBuf,
    pub(super) timing: Timing,
    backoff: Backoff,
    /// A process of this helper has been started: the next one is a restart.
    started: std::sync::atomic::AtomicBool,
}

/// Never returns: the task of a stopped helper has nothing more to do.
async fn park() -> String {
    std::future::pending().await
}

async fn stopped(rx: &mut watch::Receiver<bool>) {
    // ignored: Err means the board is gone, which also means stop
    let _ = rx.wait_for(|s| *s).await;
}

/// A key and the 0600 file that holds it.
fn write_key(file: &Path) -> std::io::Result<String> {
    let key = token::random_hex()?;
    token::write_private(file, &key)?;
    Ok(key)
}

/// Start every configured helper in the background (REQ-RT-023/AC1): the daemon and the main
/// runtime wait for none of them. Keys go to 0600 files in `key_dir` (REQ-SEC-009/AC2).
pub fn start_all(
    inst: &Arc<Instances>,
    key_dir: &Path,
    notify: &mpsc::Sender<Event>,
    timing: Timing,
) {
    let cfg = inst.config();
    let mut keys = BTreeMap::new();
    let mut failed = Vec::new();
    for id in cfg.helpers.keys() {
        let file = key_dir.join(format!("helper-{id}.key"));
        match write_key(&file) {
            Ok(key) => {
                keys.insert(id.clone(), (key, file));
            }
            Err(e) => failed.push((id, e)),
        }
    }
    inst.shared.helpers.register(&cfg, keys.clone());
    for (id, e) in failed {
        inst.shared
            .log(format!(">>> HELPER {id}: cannot write its key file: {e}"));
        // the path of the file is not for an inference-scope answer
        let why = refusal(
            ErrorCode::RuntimeStartFailed,
            format!("its key file cannot be written ({})", e.kind()),
        );
        let state = HelperState::Unavailable;
        inst.shared
            .helpers
            .set(id, |s| s.without_process(state, Some(why)));
    }
    for (id, (_, key_file)) in keys {
        supervise_one(inst, &cfg, id, key_file, notify.clone(), timing);
    }
}

fn supervise_one(
    inst: &Arc<Instances>,
    cfg: &ConfigV2,
    id: String,
    key_file: PathBuf,
    notify: mpsc::Sender<Event>,
    timing: Timing,
) {
    let Some(def) = cfg.helpers.get(&id).cloned() else {
        return;
    };
    let backoff = Backoff {
        initial: timing.backoff_initial,
        max: timing.backoff_max,
        reset: Arc::default(),
    };
    let name = format!("helper:{id}");
    let tasks = inst.shared.tasks.clone();
    let helper = Arc::new(Helper {
        inst: inst.clone(),
        id,
        def,
        key_file,
        timing,
        backoff: backoff.clone(),
        started: Default::default(),
    });
    // detached: the task lives as long as the daemon
    supervise_with(tasks, name, Some(backoff), notify, move || {
        tokio::spawn(helper.clone().attempt())
    });
}

impl Helper {
    pub(super) fn set(&self, change: impl FnOnce(&mut HelperStatus)) {
        self.inst.shared.helpers.set(&self.id, change);
    }

    pub(super) fn log(&self, line: impl std::fmt::Display) {
        self.inst
            .shared
            .log(format!(">>> HELPER {}: {line}", self.id));
    }

    /// One try: look, start, watch until the process ends. The return says why it ended.
    async fn attempt(self: Arc<Self>) -> String {
        let mut stop = self.inst.shared.helpers.stop_signal();
        // A look probes the runtime with a process of its own. It is counted like a tree, so
        // that `stop_all` does not return before a stop has dropped, and so ended, that probe.
        let looking = self.inst.shared.helpers.live_tree(&self.id);
        if *stop.borrow() {
            drop(looking);
            return park().await;
        }
        let prepared = tokio::select! {
            p = self.prepare() => Some(p),
            _ = stopped(&mut stop) => None,
        };
        match prepared {
            None => {
                drop(looking);
                park().await
            }
            Some(Ok((backend, spec, def))) => {
                drop(looking);
                self.run(backend, spec, def, stop).await
            }
            Some(Err(refused)) => {
                self.set(|s| {
                    s.without_process(HelperState::Unavailable, Some(refused.reason.clone()))
                });
                match refused.retry {
                    Retry::Backoff => {}
                    Retry::Changed(seen) => {
                        // `changed` probes too
                        let ended = tokio::select! {
                            _ = self.changed(&seen) => false,
                            _ = stopped(&mut stop) => true,
                        };
                        if ended {
                            drop(looking);
                            return park().await;
                        }
                    }
                    Retry::DaemonRestart => {
                        self.log(&refused.reason);
                        drop(looking);
                        return park().await;
                    }
                }
                refused.reason
            }
        }
    }

    /// The helper's output goes to the daemon log, not to the ring of the main runtime.
    pub(super) fn line_sink(&self) -> LineSink {
        let shared = self.inst.shared.clone();
        Arc::new(move |tag, line| shared.log(format!("{tag}: {line}")))
    }

    async fn run(
        &self,
        backend: Arc<dyn Backend>,
        spec: LaunchSpec,
        def: Option<config::RuntimeDef>,
        mut stop: watch::Receiver<bool>,
    ) -> String {
        let board = &self.inst.shared.helpers;
        // counted before the stop is looked at, so `stop_all` cannot miss this tree
        let tree = board.live_tree(&self.id);
        if *stop.borrow() {
            drop(tree);
            return park().await;
        }
        let running = match backend.start(&spec).await {
            Ok(r) => r,
            Err(e) => {
                self.log(&e);
                let why = refusal(ErrorCode::RuntimeStartFailed, "it was not started");
                self.set(|s| s.without_process(HelperState::Restarting, Some(why.clone())));
                return why;
            }
        };
        board.holds(&self.id, def);
        board.runs(&self.id, running.clone());
        let again = self.started.swap(true, Ordering::SeqCst);
        self.set(|s| {
            s.state = HelperState::Starting;
            s.pid = Some(running.pid());
            s.health = None;
            s.reason = Some("waiting for /health".into());
            s.restarts += u32::from(again);
        });
        let ended = tokio::select! {
            ended = self.watch(&backend, &running) => Some(ended),
            _ = stopped(&mut stop) => None,
        };
        // outside the select: a stop of the daemon does not cut an end that is under way
        if ended.as_ref().is_none_or(|(_, still_runs)| *still_runs) {
            let log = |line| self.log(line);
            helper_tree::end(&backend, &running, log, || tree.stuck(running.pid())).await;
        }
        let Some((why, _)) = ended else {
            drop(tree);
            return park().await;
        };
        self.log(&why);
        self.set(|s| s.without_process(HelperState::Restarting, Some(why.clone())));
        why
    }

    /// Probe `/health` until the process ends (REQ-RT-016/AC1). One that does not become
    /// healthy within the load budget counts as a crash. Returns why it is over, and whether
    /// the process still has to be ended.
    async fn watch(&self, backend: &Arc<dyn Backend>, running: &Running) -> (String, bool) {
        let started = Instant::now();
        let mut ready_since = None;
        // why an answer of `/health` was not taken as the helper's own
        let mut unproven: Option<String> = None;
        while running.exited().is_none() {
            let verdict = backend.health(running).await;
            if running.exited().is_some() {
                break;
            }
            // an answer counts only when it is the helper's own process that gave it
            let (verdict, foreign) = match verdict {
                Health::Healthy => match helper_tree::owns_port(running).await {
                    Ok(()) => {
                        unproven = None;
                        (Health::Healthy, None)
                    }
                    Err(why) => {
                        if unproven.as_ref() != Some(&why) {
                            self.log(&why);
                        }
                        unproven = Some(why.clone());
                        (Health::Unhealthy(why.clone()), Some(why))
                    }
                },
                unhealthy => (unhealthy, None),
            };
            let healthy = verdict == Health::Healthy;
            if healthy {
                ready_since.get_or_insert_with(Instant::now);
            } else if ready_since.is_none() && started.elapsed() >= self.timing.load_budget {
                let budget = self.timing.load_budget.as_millis();
                let why = match &unproven {
                    Some(why) => format!(
                        "/health answered, but {why}; it was not ready within {budget} ms and \
                         was ended"
                    ),
                    None => format!("it did not become healthy within {budget} ms and was ended"),
                };
                let why = refusal(ErrorCode::RuntimeUnhealthy, why);
                return (why, true);
            }
            self.set(|s| {
                if let Some(why) = &foreign {
                    s.state = HelperState::Starting;
                    s.reason = Some(why.clone());
                } else if ready_since.is_some() {
                    s.state = HelperState::Ready;
                    s.reason = None;
                }
                s.health = Some(match &verdict {
                    Health::Healthy => HEALTHY.into(),
                    Health::Unhealthy(e) => format!("unhealthy: {e}"),
                });
            });
            let period = Duration::from_millis(match ready_since {
                Some(_) => config::HEALTH_PROBE_MS,
                None => config::SCRATCH_HEALTH_POLL_MS,
            });
            let _ = tokio::time::timeout(period, running.wait_exit()).await;
        }
        if ready_since.is_some_and(|t| t.elapsed() > self.timing.backoff_max) {
            self.backoff.reset.store(true, Ordering::SeqCst);
            self.log("it was ready for long enough: the back-off starts again");
        }
        let exit = format!("exited: {}", running.wait_exit().await);
        match unproven {
            Some(why) => (
                format!("{exit}; before that /health answered, but {why}"),
                false,
            ),
            None => (exit, false),
        }
    }
}
