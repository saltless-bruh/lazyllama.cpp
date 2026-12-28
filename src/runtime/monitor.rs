//! Watching the main instance: its output, its exit and its health.
use super::backend::{Backend, Health, Running};
use super::helper_tree::{self, PortOwner};
use super::instances::Instances;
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
    pub(super) fn line_sink(self: &Arc<Self>) -> LineSink {
        let me = self.clone();
        Arc::new(move |tag, line| {
            me.ring.push(line.to_string());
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
        // A newer instance may already hold the slot: only clear our own.
        {
            let mut slot = self.main.lock().await;
            if slot
                .as_ref()
                .is_some_and(|m| m.running.pid() == running.pid())
            {
                *slot = None;
            }
        }
        if stopping.load(Ordering::SeqCst) {
            self.shared.log(format!("runtime: stopped ({how})"));
            return;
        }
        self.ready.send_replace(UpstreamState::Down);
        self.shared.log(format!(
            "runtime: exited on its own ({how}); last output:\n{}",
            self.ring.tail(CRASH_TAIL_LINES).join("\n")
        ));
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
            ever_healthy |= ok;
            // Once healthy, a failed probe does not hold requests back while the port is the
            // runtime's own: they get the runtime's error, and status shows the failed probe.
            let now = if ever_healthy && !lost {
                UpstreamState::Up
            } else {
                UpstreamState::Starting
            };
            // a stop says `Down` after it has set `stopping`: this never undoes it
            self.ready.send_modify(|s| {
                if !stopping.load(Ordering::SeqCst) {
                    *s = now;
                }
            });
            // While it starts (up to `model_load_ms`), a failed probe is not a fault yet.
            let starting = !ever_healthy && started.elapsed() < load_budget;
            let text = match &verdict {
                Health::Healthy => "healthy".to_string(),
                Health::Unhealthy(e) => format!("unhealthy: {e}"),
            };
            *self
                .shared
                .runtime_health
                .write()
                .unwrap_or_else(|p| p.into_inner()) = Some(text);
            // A model the daemon did not load is unloaded; DEGRADED stays for this tick.
            let anomaly = ok && self.reconcile_tick().await;
            match (ok, self.shared.state()) {
                (true, DaemonState::Degraded) if anomaly => {}
                (true, DaemonState::Degraded) => {
                    self.shared.apply(Input::Recover);
                }
                (true, DaemonState::Starting) => {
                    self.shared.apply(Input::Started);
                }
                (false, DaemonState::Ready) if !starting => {
                    self.shared.apply(Input::Degrade);
                }
                _ => {}
            }
            let _ = tokio::time::timeout(period, running.wait_exit()).await;
        }
    }

    /// Another process has the runtime's port: nothing is sent to it, the start has failed and
    /// the runtime that could not have the port is ended.
    async fn refuse_port(&self, running: &Running, why: &str) {
        self.ready.send_replace(UpstreamState::Down); // first: a waiter for `Up` gives up
        let _tree = self.tree.lock().await;
        let mut slot = self.main.lock().await;
        let current = slot.as_ref().is_some_and(|m| {
            m.running.pid() == running.pid() && !m.stopping.load(Ordering::SeqCst)
        });
        if !current {
            return;
        }
        // a stop that fails is logged by `end_locked`, and the handle stays
        let _ignored = self.end_locked(&mut slot).await;
        self.start_failed(&format!(
            "RUNTIME_START_FAILED: {why}; no request is sent to it"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::Untold;

    /// Verifies: REQ-SEC-009/AC1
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
