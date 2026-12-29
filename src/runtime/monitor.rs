//! Watching the main instance: its output, its exit and its health.
use super::backend::{Backend, Health, Running};
use super::capability::CapabilitySet;
use super::extra_args::{REDACTED, config_secrets};
use super::helper_tree::{self, PortOwner};
use super::instances::{Instances, MainInstance};
use super::launch::LineSink;
use crate::daemon::state::{DaemonState, Input};
use crate::proxy::UpstreamState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Runtime output lines copied into a crash note when the runtime dies on its own.
const CRASH_TAIL_LINES: usize = 20;

/// The ownership lookups that could not tell who has the port.
#[derive(Default)]
struct Untold(Option<String>);

struct Note {
    /// Not said yet.
    new: bool,
    /// The lookup before could not tell either: ownership is no longer shown.
    lost: bool,
}

impl Untold {
    /// One lookup that cannot tell is not yet a loss: the one before showed the runtime's own.
    fn note(&mut self, why: &str) -> Note {
        let note = Note {
            new: self.0.as_deref() != Some(why),
            lost: self.0.is_some(),
        };
        self.0 = Some(why.to_string());
        note
    }

    fn told(&mut self) {
        self.0 = None;
    }
}

impl Instances {
    /// Each output line goes to the log ring and to the daemon log (REQ-DMN-011).
    /// A credential of the config is taken out of a line before it is kept anywhere.
    pub(super) fn line_sink(self: &Arc<Self>, caps: CapabilitySet) -> LineSink {
        let me = self.clone();
        Arc::new(move |tag, line| {
            let secrets = config_secrets(&me.config(), Some(&caps));
            let line = secrets
                .iter()
                .fold(line.to_string(), |l, s| l.replace(s.as_str(), REDACTED));
            me.ring.push(line.clone());
            me.shared.log(format!("{tag}: {line}"));
        })
    }

    pub(super) fn watch(
        self: &Arc<Self>,
        backend: &Arc<dyn Backend>,
        running: &Running,
        stopping: &Arc<AtomicBool>,
    ) {
        let me = self.clone();
        let (r, s) = (running.clone(), stopping.clone());
        tokio::spawn(async move { me.watch_exit(r, s).await });
        let me = self.clone();
        let (b, r, s) = (backend.clone(), running.clone(), stopping.clone());
        tokio::spawn(async move { me.watch_health(b, r, s).await });
    }

    async fn watch_exit(self: Arc<Self>, running: Running, stopping: Arc<AtomicBool>) {
        let how = running.wait_exit().await;
        // All under the slot lock, so that no start comes in between: what is said here is said
        // of the instance that ended, never of one that has taken its place.
        let mut slot = self.main.lock().await;
        let current = slot
            .as_ref()
            .is_some_and(|m| m.running.pid() == running.pid());
        if current {
            *slot = None;
        }
        if stopping.load(Ordering::SeqCst) {
            self.shared.log(format!("runtime: stopped ({how})"));
            return;
        }
        self.shared.log(format!(
            "runtime: exited on its own ({how}); last output:\n{}",
            self.ring.tail(CRASH_TAIL_LINES).join("\n")
        ));
        if !current {
            return;
        }
        self.runtime_down();
        *self
            .shared
            .runtime_health
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(format!("exited: {how}"));
        self.shared.apply(Input::Crash);
    }

    /// Probe `/health` every `HEALTH_PROBE_MS` while the runtime runs (REQ-RT-016/AC1). The
    /// runtime is `Up`, and may be sent the key, only once the listener that answered is shown
    /// to be its own, and only while it still is (REQ-SEC-009): after the first healthy probe
    /// ownership is judged on every tick, whatever `/health` says.
    async fn watch_health(
        self: Arc<Self>,
        backend: Arc<dyn Backend>,
        running: Running,
        stopping: Arc<AtomicBool>,
    ) {
        let period = Duration::from_millis(crate::config::HEALTH_PROBE_MS);
        let started = tokio::time::Instant::now();
        let load_budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        let mut ever_healthy = false;
        let mut untold = Untold::default();
        while running.exited().is_none() && !stopping.load(Ordering::SeqCst) {
            let mut verdict = backend.health(&running).await;
            if running.exited().is_some() {
                break;
            }
            let mut lost = false;
            if ever_healthy || verdict == Health::Healthy {
                match helper_tree::port_owner(&running, "runtime").await {
                    PortOwner::Ours => untold.told(),
                    PortOwner::Unknown(why) => {
                        let note = untold.note(&why);
                        if note.new {
                            let text = "runtime: the owner of its port cannot be told";
                            self.shared.log(format!("{text}: {why}"));
                        }
                        lost = note.lost;
                        verdict = Health::Unhealthy(why);
                    }
                    PortOwner::Foreign(why) => {
                        if running.exited().is_none() {
                            self.refuse_port(&running, &why).await;
                        }
                        break;
                    }
                }
            }
            let ok = verdict == Health::Healthy;
            // a runtime with no router holds its one model from its first healthy probe on
            let first = ok && !ever_healthy;
            let single = if first {
                self.single_model().await
            } else {
                None
            };
            ever_healthy |= ok;
            // Once healthy, a failed probe does not hold requests back while the port is the
            // runtime's own: they get the runtime's error, and status shows the failed probe.
            let now = if ever_healthy && !lost {
                UpstreamState::Up
            } else {
                UpstreamState::Starting
            };
            // While it starts (up to `model_load_ms`), a failed probe is not a fault yet.
            let starting = !ever_healthy && started.elapsed() < load_budget;
            let text = match &verdict {
                Health::Healthy => "healthy".to_string(),
                Health::Unhealthy(e) => format!("unhealthy: {e}"),
            };
            // the probes above took their time: the instance may have ended or been replaced
            let found = || {
                if let Some(id) = &single {
                    self.note_found(id); // before `Up`: who waits for it sees the model
                }
                self.ready.send_replace(now);
                *self
                    .shared
                    .runtime_health
                    .write()
                    .unwrap_or_else(|p| p.into_inner()) = Some(text);
            };
            if self.while_current(&running, found).await.is_none() {
                break;
            }
            if first {
                tokio::spawn(self.clone().probe_running_api(running.clone()));
            }
            // A model the daemon did not load is unloaded; DEGRADED stays for this tick.
            let anomaly = ok && self.reconcile_tick().await;
            let judged = || self.judge(ok, anomaly, starting);
            if self.while_current(&running, judged).await.is_none() {
                break;
            }
            let _ = tokio::time::timeout(period, running.wait_exit()).await;
        }
    }

    /// The daemon state after a probe that found the runtime `ok` or not.
    fn judge(&self, ok: bool, anomaly: bool, starting: bool) {
        let input = match (ok, self.shared.state()) {
            (true, DaemonState::Degraded) if anomaly => return,
            (true, DaemonState::Degraded) => Input::Recover,
            (true, DaemonState::Starting) => Input::Started,
            (false, DaemonState::Ready) if !starting => Input::Degrade,
            _ => return,
        };
        self.shared.apply(input);
    }

    /// Run `write` only if `running` is still the instance in the slot, and alive. Under the slot
    /// lock, which `watch_exit`, a stop and a start hold while they say what became of it: none
    /// of them comes between the look and the write. `None`: nothing was written.
    async fn while_current<T>(&self, running: &Running, write: impl FnOnce() -> T) -> Option<T> {
        let slot = self.main.lock().await;
        is_current(&slot, running).then(write)
    }

    /// Another process has the runtime's port: nothing is sent to it, the start has failed and
    /// the runtime that could not have the port is ended.
    async fn refuse_port(&self, running: &Running, why: &str) {
        // `Down` first, so that a waiter for `Up` gives up: it may hold `tree`. Under the slot
        // lock alone, and only for the instance that is judged.
        let down = || self.runtime_down();
        if self.while_current(running, down).await.is_none() {
            return;
        }
        let _tree = self.tree.lock().await;
        let mut slot = self.main.lock().await;
        if !is_current(&slot, running) {
            return;
        }
        // a stop that fails is logged by `end_locked`, and the handle stays
        let _ignored = self.end_locked(&mut slot).await;
        self.start_failed(&format!(
            "RUNTIME_START_FAILED: {why}; no request is sent to it"
        ));
    }
}

/// `running` is the instance in `slot`, it lives, and nobody is ending it.
fn is_current(slot: &Option<MainInstance>, running: &Running) -> bool {
    slot.as_ref().is_some_and(|m| {
        m.running.pid() == running.pid()
            && m.running.exited().is_none()
            && !m.stopping.load(Ordering::SeqCst)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
pub(super) mod tests {
    use super::{Instances, MainInstance, Running, Untold, UpstreamState};
    use crate::daemon::server::{HostFacts, RuntimeModeName, Shared};
    use crate::daemon::state::{DaemonState, Input};
    use crate::runtime::instances::{MainCfg, ResidentUnit};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::watch;

    fn running(pid: u32, exit: Option<&str>) -> Running {
        let (tx, rx) = watch::channel(exit.map(str::to_string));
        std::mem::forget(tx); // the channel stays open, as a live guard's does
        Running::new(pid, 1, rx)
    }

    /// Instances that start nothing, for a runtime that a test plays on `port`.
    pub(in crate::runtime) fn bare(port: u16) -> (Arc<Instances>, Arc<Shared>) {
        let host = HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 1,
            ram_total_gb: 1.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        };
        let shared = Shared::new(host, RuntimeModeName::Managed);
        let file = std::path::Path::new("config.toml");
        let cfg = crate::config::parse_v2("schema_version = 2\n", file, &|_| None).unwrap();
        let main = MainCfg {
            port,
            router_ini: None,
            state_dir: "/nonexistent".into(),
            key_file: "/nonexistent".into(),
            api_key: String::new(),
        };
        let inst = Instances::new(cfg, Default::default(), vec![], main, shared.clone()).unwrap();
        (inst, shared)
    }

    /// Instances whose slot holds a new instance, pid 2, that is up and serves.
    async fn replaced() -> (Arc<Instances>, Arc<Shared>) {
        let (inst, shared) = bare(1);
        *inst.main.lock().await = Some(MainInstance {
            unit: ResidentUnit {
                runtime: "r".into(),
                profile: None,
                env_hash: Default::default(),
            },
            running: running(2, None),
            stopping: Arc::default(),
            applied: None,
        });
        inst.ready.send_replace(UpstreamState::Up);
        shared.apply(Input::Started);
        (inst, shared)
    }

    fn untouched(inst: &Instances, shared: &Shared) {
        assert_eq!(*inst.ready.borrow(), UpstreamState::Up, "marked Down");
        assert_eq!(*inst.ends_signal().borrow(), 0, "counted as ended");
        assert_eq!(shared.state(), DaemonState::Ready);
    }

    /// What a probe found is written only of the instance that runs.
    #[tokio::test]
    async fn only_the_live_instance_in_the_slot_is_written_about() {
        let (inst, _shared) = replaced().await;
        let live = inst.while_current(&running(2, None), || ()).await;
        assert!(live.is_some());
        let old = inst.while_current(&running(1, None), || ()).await;
        assert!(old.is_none());
        inst.main.lock().await.as_mut().unwrap().running = running(2, Some("signal 9"));
        let ended = inst.while_current(&running(2, None), || ()).await;
        assert!(
            ended.is_none(),
            "it has exited, and its watcher has not said so yet"
        );
    }

    /// The exit of an instance that the slot no longer holds says nothing of the one it holds.
    #[tokio::test]
    async fn the_exit_of_a_replaced_instance_leaves_the_new_one_up() {
        let (inst, shared) = replaced().await;
        let old = running(1, Some("signal 9"));
        inst.clone()
            .watch_exit(old, Arc::new(AtomicBool::new(false)))
            .await;
        untouched(&inst, &shared);
    }

    /// A monitor that is behind cannot refuse the port of the instance that replaced its own.
    #[tokio::test]
    async fn a_stale_refusal_leaves_the_new_instance_up() {
        let (inst, shared) = replaced().await;
        inst.refuse_port(&running(1, None), "port 1 is served by pid 9")
            .await;
        untouched(&inst, &shared);
    }

    #[test]
    fn one_lookup_that_cannot_tell_is_not_yet_a_loss_and_is_said_once() {
        let mut untold = Untold::default();
        let first = untold.note("x");
        assert!(first.new && !first.lost);
        let second = untold.note("x");
        assert!(!second.new && second.lost);
        untold.told();
        let again = untold.note("x");
        assert!(again.new && !again.lost);
    }
}
