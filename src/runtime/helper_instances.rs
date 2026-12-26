//! The helper instances (REQ-RT-023, DEC-18): each configured helper is its own guarded
//! process tree on the CPU, watched and restarted by its own supervised task. A helper never
//! takes the main slot, the tree lock, the ensure lock or the in-flight counter, so nothing
//! that starts, stops or switches the main runtime reaches it.
use super::backend::{Backend, Health, Running};
use super::capability::CapabilitySet;
use super::helper_board::{HelperState, HelperStatus, Timing};
use super::helper_launch::{helper_env, refusal, role_args};
use super::instances::Instances;
use super::launch::{LaunchSpec, LineSink, single_model_args};
use crate::config::{self, ConfigV2, HelperDef, availability};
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
struct Helper {
    inst: Arc<Instances>,
    id: String,
    def: HelperDef,
    key_file: PathBuf,
    timing: Timing,
    backoff: Backoff,
    /// A process of this helper has been started: the next one is a restart.
    started: std::sync::atomic::AtomicBool,
}

/// Why no process was started.
struct Refused {
    reason: String,
    /// The runtime cannot do it: not tried again until its binary or its config changes.
    until_changed: Option<Box<Seen>>,
}

/// What a missing capability was judged from.
#[derive(PartialEq)]
struct Seen {
    def: Option<config::RuntimeDef>,
    caps: CapabilitySet,
}

impl From<String> for Refused {
    fn from(reason: String) -> Self {
        Refused {
            reason,
            until_changed: None,
        }
    }
}

/// Never returns: the task of a stopped helper has nothing more to do.
async fn park() -> String {
    std::future::pending().await
}

async fn stopped(rx: &mut watch::Receiver<bool>) {
    // ignored: Err means the board is gone, which also means stop
    let _ = rx.wait_for(|s| *s).await;
}

/// Start every configured helper in the background (REQ-RT-023/AC1): the daemon and the main
/// runtime wait for none of them. Keys go to 0600 files in `key_dir` (REQ-SEC-009/AC2).
pub fn start_all(
    inst: &Arc<Instances>,
    key_dir: &Path,
    notify: &mpsc::Sender<Event>,
    timing: Timing,
) -> std::io::Result<()> {
    let cfg = inst.config();
    let mut keys = BTreeMap::new();
    for id in cfg.helpers.keys() {
        let key = token::random_hex()?;
        let file = key_dir.join(format!("helper-{id}.key"));
        token::write_private(&file, &key)?;
        keys.insert(id.clone(), (key, file));
    }
    inst.shared.helpers.register(&cfg, keys.clone());
    for (id, (_, key_file)) in keys {
        supervise_one(inst, &cfg, id, key_file, notify.clone(), timing);
    }
    Ok(())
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
    fn set(&self, change: impl FnOnce(&mut HelperStatus)) {
        self.inst.shared.helpers.set(&self.id, change);
    }

    fn log(&self, line: impl std::fmt::Display) {
        self.inst
            .shared
            .log(format!(">>> HELPER {}: {line}", self.id));
    }

    /// One try: look, start, watch until the process ends. The return says why it ended.
    async fn attempt(self: Arc<Self>) -> String {
        let mut stop = self.inst.shared.helpers.stop_signal();
        if *stop.borrow() {
            return park().await;
        }
        let prepared = tokio::select! {
            p = self.prepare() => p,
            _ = stopped(&mut stop) => return park().await,
        };
        match prepared {
            Ok((backend, spec)) => self.run(backend, spec, stop).await,
            Err(refused) => {
                self.set(|s| {
                    s.without_process(HelperState::Unavailable, Some(refused.reason.clone()))
                });
                if let Some(seen) = refused.until_changed {
                    tokio::select! {
                        _ = self.changed(&seen) => {}
                        _ = stopped(&mut stop) => return park().await,
                    }
                }
                refused.reason
            }
        }
    }

    /// The model, the runtime's capabilities, the env and the port, in this order.
    async fn prepare(&self) -> Result<(Arc<dyn Backend>, LaunchSpec), Refused> {
        let cfg = self.inst.config();
        let runtime = self.def.runtime.as_str();
        self.model_readable()?;
        let (backend, caps) = self.probe(&cfg).await?;
        let needs = |reason: String| Refused {
            reason,
            until_changed: Some(Box::new(Seen {
                def: cfg.runtimes.get(runtime).cloned(),
                caps: caps.clone(),
            })),
        };
        let role = role_args(&self.def, &caps).map_err(needs)?;
        let runtime_env = cfg.runtimes.get(runtime).map(|r| r.env.clone());
        let env = helper_env(
            &self.inst.daemon_env,
            &runtime_env.unwrap_or_default(),
            &self.def,
            &caps,
        )?;
        self.report_dropped(&env.dropped);
        if let Err(holder) = super::health::port_free(self.def.port).await {
            let by = holder.map_or_else(|| "an unknown process".into(), |p| format!("pid {p}"));
            let why = format!("port {} is held by {by}", self.def.port);
            return Err(refusal(ErrorCode::RuntimeStartFailed, why).into());
        }
        let argv = single_model_args(
            &self.def.model.to_string_lossy(),
            &self.id,
            &role,
            self.def.port,
            &self.key_file.to_string_lossy(),
        );
        self.log(format!(
            "argv {}; env CUDA_VISIBLE_DEVICES=\"\", hash {}",
            argv.join(" "),
            super::env::hex(&env.env.hash())
        ));
        let spec = LaunchSpec {
            argv: argv.into_iter().map(Into::into).collect(),
            env: env.env,
            port: self.def.port,
            log_tag: format!("helper:{}", self.id),
            on_line: self.line_sink(),
        };
        Ok((backend, spec))
    }

    fn model_readable(&self) -> Result<(), String> {
        let mut only = ConfigV2::default();
        only.helpers.insert(self.id.clone(), self.def.clone());
        let Some(Err(why)) = availability(&only).helpers.remove(&self.id) else {
            return Ok(());
        };
        // the path stays in the log: status is an inference-scope answer
        self.log(format!("{}: {}", why.code, why.reason));
        Err(refusal(
            ErrorCode::ModelNotFound,
            "the model file is missing, unreadable or not a GGUF file (see the daemon log)",
        ))
    }

    /// What the runtime of this helper can do. Nothing is published to the capability board,
    /// which describes what the main runtime runs.
    async fn probe(&self, cfg: &ConfigV2) -> Result<(Arc<dyn Backend>, CapabilitySet), String> {
        let runtime = self.def.runtime.as_str();
        let failed = |why: String| {
            self.log(why);
            refusal(
                ErrorCode::RuntimeNotFound,
                format!("runtime {runtime:?} cannot be probed (see the daemon log)"),
            )
        };
        let backend = self
            .inst
            .backend(runtime)
            .ok_or_else(|| failed(format!("unknown runtime {runtime:?}")))?;
        let def = cfg.runtimes.get(runtime);
        if let Some(known) = def.and_then(|d| self.inst.facts.get(runtime, d)) {
            return Ok((backend, known.caps));
        }
        let (env, _) = self
            .inst
            .env_of(cfg, runtime, None)
            .map_err(|e| failed(e.to_string()))?;
        let (caps, _) = self
            .inst
            .capabilities(runtime, backend.executable(), &env, cfg)
            .await
            .map_err(|e| failed(e.to_string()))?;
        Ok((backend, caps))
    }

    /// Returns when the runtime's settings or the capabilities of its build are not `seen`.
    async fn changed(&self, seen: &Seen) {
        loop {
            tokio::time::sleep(self.timing.backoff_initial).await;
            let cfg = self.inst.config();
            let def = cfg.runtimes.get(&self.def.runtime).cloned();
            if def != seen.def {
                return;
            }
            match self.probe(&cfg).await {
                Ok((_, caps)) if caps == seen.caps => {}
                _ => return,
            }
        }
    }

    /// One line per name, once: the operator set it for the main runtime.
    fn report_dropped(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let line = format!(
            "runtime env {} dropped from the env of helper {}: a helper uses no GPU",
            names.join(", "),
            self.id
        );
        let mut seen = self.inst.warned.lock().unwrap_or_else(|p| p.into_inner());
        if seen.insert(line.clone()) {
            self.inst.shared.log(format!(">>> ENV: {line}"));
        }
    }

    /// The helper's output goes to the daemon log, not to the ring of the main runtime.
    fn line_sink(&self) -> LineSink {
        let shared = self.inst.shared.clone();
        Arc::new(move |tag, line| shared.log(format!("{tag}: {line}")))
    }

    async fn run(
        &self,
        backend: Arc<dyn Backend>,
        spec: LaunchSpec,
        mut stop: watch::Receiver<bool>,
    ) -> String {
        let board = &self.inst.shared.helpers;
        // counted before the stop is looked at, so `stop_all` cannot miss this tree
        let tree = board.live_tree();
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
        let again = self.started.swap(true, Ordering::SeqCst);
        self.set(|s| {
            s.state = HelperState::Starting;
            s.pid = Some(running.pid());
            s.health = None;
            s.reason = Some("waiting for /health".into());
            s.restarts += u32::from(again);
        });
        let why = tokio::select! {
            why = self.watch(&backend, &running) => why,
            _ = stopped(&mut stop) => {
                self.end(&backend, &running).await;
                drop(tree);
                return park().await;
            }
        };
        self.log(&why);
        self.set(|s| s.without_process(HelperState::Restarting, Some(why.clone())));
        why
    }

    async fn end(&self, backend: &Arc<dyn Backend>, running: &Running) {
        if let Err(e) = backend.stop(running).await {
            self.log(e);
        }
    }

    /// Probe `/health` until the process ends (REQ-RT-016/AC1). One that does not become
    /// healthy within the load budget is ended and counts as a crash.
    async fn watch(&self, backend: &Arc<dyn Backend>, running: &Running) -> String {
        let started = Instant::now();
        let mut ready_since = None;
        while running.exited().is_none() {
            let verdict = backend.health(running).await;
            if running.exited().is_some() {
                break;
            }
            let healthy = verdict == Health::Healthy;
            if healthy {
                ready_since.get_or_insert_with(Instant::now);
            } else if ready_since.is_none() && started.elapsed() >= self.timing.load_budget {
                self.end(backend, running).await;
                let budget = self.timing.load_budget.as_millis();
                return refusal(
                    ErrorCode::RuntimeUnhealthy,
                    format!("it did not become healthy within {budget} ms and was ended"),
                );
            }
            self.set(|s| {
                if ready_since.is_some() {
                    s.state = HelperState::Ready;
                    s.reason = None;
                }
                s.health = Some(match &verdict {
                    Health::Healthy => "healthy".into(),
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
        }
        format!("exited: {}", running.wait_exit().await)
    }
}
