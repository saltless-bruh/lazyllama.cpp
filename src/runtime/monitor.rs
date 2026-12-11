//! Watching a running managed runtime: its output, its exit and its health.
use super::{CRASH_TAIL_LINES, Runtime, guard, health};
use crate::daemon::state::{DaemonState, Input};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;

impl Runtime {
    pub(super) fn capture(
        self: &Arc<Self>,
        out: Option<std::process::ChildStdout>,
        err: Option<std::process::ChildStderr>,
    ) {
        let readers: Vec<Box<dyn tokio::io::AsyncRead + Unpin + Send>> = [
            out.and_then(|o| tokio::process::ChildStdout::from_std(o).ok())
                .map(|o| Box::new(o) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            err.and_then(|e| tokio::process::ChildStderr::from_std(e).ok())
                .map(|e| Box::new(e) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for r in readers {
            let me = self.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(r).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(m) = &me.managed {
                        if let Some(g) = line.strip_prefix(guard::GROUP_LINE) {
                            *m.group.lock().unwrap_or_else(|p| p.into_inner()) =
                                g.trim().parse().ok();
                        }
                        m.ring.push(line.clone());
                    }
                    me.shared.log(format!("runtime: {line}"));
                }
            });
        }
    }

    pub(super) async fn wait_exit(self: Arc<Self>, mut child: std::process::Child) {
        let status = tokio::task::spawn_blocking(move || child.wait()).await;
        let Some(m) = &self.managed else { return };
        *m.guard_pid.lock().await = None;
        m.running.send_replace(false);
        m.ready.send_replace(crate::proxy::UpstreamState::Down);
        // The guard normally ends the group itself; if it was killed, nothing did (REQ-SVC-002).
        if let Some(g) = m.group.lock().unwrap_or_else(|p| p.into_inner()).take()
            && let Some(pg) = rustix::process::Pid::from_raw(g)
        {
            let _ = rustix::process::kill_process_group(pg, rustix::process::Signal::KILL);
        }
        let how = match status {
            Ok(Ok(s)) => s.to_string(),
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        if m.stopping.load(Ordering::SeqCst) {
            self.shared.log(format!("runtime: stopped ({how})"));
            return;
        }
        self.shared.log(format!(
            "runtime: exited on its own ({how}); last output:\n{}",
            m.ring.tail(CRASH_TAIL_LINES).join("\n")
        ));
        *self
            .shared
            .runtime_health
            .write()
            .unwrap_or_else(|p| p.into_inner()) = Some(format!("exited: {how}"));
        self.shared.apply(Input::Crash);
    }

    /// Probe `/health` every `HEALTH_PROBE_MS` while the runtime runs (REQ-RT-016/AC1).
    pub(super) async fn watch_health(self: Arc<Self>) {
        let Some(m) = &self.managed else { return };
        let mut running = m.running.subscribe();
        let period = Duration::from_millis(crate::config::HEALTH_PROBE_MS);
        let started = tokio::time::Instant::now();
        let load_budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        let mut ever_healthy = false;
        while *running.borrow() {
            let verdict = health::probe(&m.http, m.cfg.port).await;
            if !*running.borrow() {
                break;
            }
            ever_healthy |= verdict.is_ok();
            // Once healthy, a failed probe does not hold requests back: they get the runtime's
            // own error, and status shows the failed probe.
            m.ready.send_replace(if ever_healthy {
                crate::proxy::UpstreamState::Up
            } else {
                crate::proxy::UpstreamState::Starting
            });
            // While it starts (up to `model_load_ms`), a failed probe is not a fault yet.
            let starting = !ever_healthy && started.elapsed() < load_budget;
            let text = match &verdict {
                Ok(()) => "healthy".to_string(),
                Err(e) => format!("unhealthy: {e}"),
            };
            *self
                .shared
                .runtime_health
                .write()
                .unwrap_or_else(|p| p.into_inner()) = Some(text);
            match (verdict.is_ok(), self.shared.state()) {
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
            let _ = tokio::time::timeout(period, running.changed()).await;
        }
    }
}
