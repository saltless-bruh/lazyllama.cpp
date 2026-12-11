//! Watching the main instance: its output, its exit and its health.
use super::backend::{Backend, Health, Running};
use super::instances::Instances;
use super::launch::LineSink;
use crate::daemon::state::{DaemonState, Input};
use crate::proxy::UpstreamState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Runtime output lines copied into a crash note when the runtime dies on its own.
const CRASH_TAIL_LINES: usize = 20;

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
        let (b, r) = (backend.clone(), running.clone());
        tokio::spawn(async move { me.watch_health(b, r).await });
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

    /// Probe `/health` every `HEALTH_PROBE_MS` while the runtime runs (REQ-RT-016/AC1).
    async fn watch_health(self: Arc<Self>, backend: Arc<dyn Backend>, running: Running) {
        let period = Duration::from_millis(crate::config::HEALTH_PROBE_MS);
        let started = tokio::time::Instant::now();
        let load_budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        let mut ever_healthy = false;
        while running.exited().is_none() {
            let verdict = backend.health(&running).await;
            if running.exited().is_some() {
                break;
            }
            let ok = verdict == Health::Healthy;
            ever_healthy |= ok;
            // Once healthy, a failed probe does not hold requests back: they get the runtime's
            // own error, and status shows the failed probe.
            self.ready.send_replace(if ever_healthy {
                UpstreamState::Up
            } else {
                UpstreamState::Starting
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
}
