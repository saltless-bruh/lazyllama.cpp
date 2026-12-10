//! The runtime (`llama-server`) and who owns it (REQ-SVC-001): the daemon (managed) or systemd
//! (external). P3 runs exactly one runtime, id `"default"`.
pub mod guard;
pub mod health;
pub mod logs;
pub mod process;

use crate::config::{ConfigV1, ProcessMode};
use crate::daemon::server::Shared;
use crate::daemon::state::{DaemonState, Input};
use logs::{LOG_RING_LINES, LogRing};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
use tokio::sync::{Mutex, watch};

/// Runtime output lines copied into a crash note when the runtime dies on its own.
const CRASH_TAIL_LINES: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Managed { binary: PathBuf },
    External { unit: String },
}

/// Managed only when `llama_server` is set and the mode is not forced to external; the second
/// value is the start-up log line saying why (REQ-SVC-001/AC2).
pub fn effective_mode(cfg: &ConfigV1, unit: &str) -> (Mode, String) {
    match (&cfg.llama_server, cfg.runtime_process_mode) {
        (Some(_), Some(ProcessMode::External)) => (
            Mode::External { unit: unit.into() },
            format!(
                "runtime: external mode (runtime_process_mode = \"external\"); systemd unit {unit} owns llama-server"
            ),
        ),
        (Some(bin), _) => (
            Mode::Managed {
                binary: PathBuf::from(bin),
            },
            format!("runtime: managed mode; the daemon starts {bin}"),
        ),
        (None, _) => (
            Mode::External { unit: unit.into() },
            format!(
                "runtime: external mode (no llama_server in the config); systemd unit {unit} owns llama-server"
            ),
        ),
    }
}

/// The managed command line: the operator's `launch_router.sh`, plus a per-start API key.
pub fn router_args(router_ini: Option<&str>, port: u16, api_key: &str) -> Vec<String> {
    let mut a = Vec::new();
    if let Some(ini) = router_ini {
        a.extend(["--models-preset".to_string(), ini.to_string()]);
    }
    a.extend(
        [
            "--models-max",
            "1",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--api-key",
            api_key,
        ]
        .map(String::from),
    );
    a
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EmergencyReport {
    pub mode: &'static str,
    pub stopped: bool,
    pub error: Option<String>,
    /// `null` when VRAM could not be read (INV-18).
    pub vram_before_mb: Option<f64>,
    pub vram_after_mb: Option<f64>,
}

pub struct ManagedCfg {
    pub binary: PathBuf,
    pub router_ini: Option<String>,
    pub port: u16,
    pub api_key: String,
    pub term_grace_ms: u64,
}

pub struct Runtime {
    pub mode: Mode,
    /// External mode: where the unit lives (user or system manager).
    pub scope: crate::service::systemd::Scope,
    managed: Option<Managed>,
    shared: Arc<Shared>,
}

struct Managed {
    cfg: ManagedCfg,
    spawner: process::Spawner,
    guard_pid: Mutex<Option<u32>>,
    running: watch::Sender<bool>,
    /// The last health probe passed; requests wait on it (see `ready_rx`).
    healthy: watch::Sender<bool>,
    stopping: AtomicBool,
    ring: LogRing,
    http: reqwest::Client,
}

impl Runtime {
    pub fn external(
        unit: String,
        scope: crate::service::systemd::Scope,
        shared: Arc<Shared>,
    ) -> Arc<Runtime> {
        Arc::new(Runtime {
            mode: Mode::External { unit },
            scope,
            managed: None,
            shared,
        })
    }

    pub fn managed(cfg: ManagedCfg, shared: Arc<Shared>) -> std::io::Result<Arc<Runtime>> {
        Ok(Arc::new(Runtime {
            mode: Mode::Managed {
                binary: cfg.binary.clone(),
            },
            scope: crate::service::systemd::Scope::User,
            managed: Some(Managed {
                cfg,
                spawner: process::Spawner::start()?,
                guard_pid: Mutex::new(None),
                running: watch::channel(false).0,
                healthy: watch::channel(false).0,
                stopping: AtomicBool::new(false),
                ring: LogRing::with_capacity(LOG_RING_LINES),
                http: reqwest::Client::new(),
            }),
            shared,
        }))
    }

    /// Managed mode: `true` while the runtime answers `/health`. The proxy waits on it, so a
    /// request that arrives while the runtime starts waits instead of failing.
    pub fn ready_rx(&self) -> Option<watch::Receiver<bool>> {
        self.managed.as_ref().map(|m| m.healthy.subscribe())
    }

    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Managed { .. } => "managed",
            Mode::External { .. } => "external",
        }
    }

    /// Managed: start the guard and the runtime, then watch health. External: `systemctl start`.
    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let Some(m) = &self.managed else {
            return self.systemctl("start").await;
        };
        let mut guard = m.guard_pid.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        if self.shared.state() == DaemonState::Crashed {
            self.shared.apply(Input::ManualStart);
        }
        if let Err(holder) = health::port_free(m.cfg.port).await {
            let who = holder.map_or_else(|| "an unknown process".into(), |p| format!("pid {p}"));
            let msg = format!(
                "RUNTIME_START_FAILED: port {} is held by {who}; stop it first (for example llama-router.service)",
                m.cfg.port
            );
            self.shared.log(format!("runtime: {msg}"));
            *self
                .shared
                .runtime_health
                .write()
                .unwrap_or_else(|p| p.into_inner()) = Some(format!("unhealthy: {msg}"));
            self.shared.apply(Input::Degrade);
            return Err(msg);
        }
        let mut child =
            m.spawner.spawn(self.guard_command(m)).await.map_err(|e| {
                format!("RUNTIME_START_FAILED: cannot start the runtime guard: {e}")
            })?;
        *guard = Some(child.id());
        m.stopping.store(false, Ordering::SeqCst);
        m.running.send_replace(true);
        self.capture(child.stdout.take(), child.stderr.take());
        let me = self.clone();
        tokio::spawn(async move { me.wait_exit(child).await });
        let me = self.clone();
        tokio::spawn(async move { me.watch_health().await });
        self.shared.log(format!(
            "runtime: started (guard pid {}) on 127.0.0.1:{}",
            guard.unwrap_or(0),
            m.cfg.port
        ));
        Ok(())
    }

    fn guard_command(&self, m: &Managed) -> std::process::Command {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("saltnitor"));
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("runtime-guard")
            .args(["--parent", &std::process::id().to_string()])
            .args(["--term-grace-ms", &m.cfg.term_grace_ms.to_string()])
            .arg("--")
            .arg(&m.cfg.binary)
            .args(router_args(
                m.cfg.router_ini.as_deref(),
                m.cfg.port,
                &m.cfg.api_key,
            ))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        cmd
    }

    fn capture(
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
                        m.ring.push(line.clone());
                    }
                    me.shared.log(format!("runtime: {line}"));
                }
            });
        }
    }

    async fn wait_exit(self: Arc<Self>, mut child: std::process::Child) {
        let status = tokio::task::spawn_blocking(move || child.wait()).await;
        let Some(m) = &self.managed else { return };
        *m.guard_pid.lock().await = None;
        m.running.send_replace(false);
        m.healthy.send_replace(false);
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
    async fn watch_health(self: Arc<Self>) {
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
            m.healthy.send_replace(verdict.is_ok());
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

    /// Managed: SIGTERM the guard (it ends the group, SIGKILL after grace) and wait for it.
    /// External: `systemctl stop`.
    pub async fn stop(&self) -> Result<(), String> {
        let Some(m) = &self.managed else {
            return self.systemctl("stop").await;
        };
        let Some(pid) = *m.guard_pid.lock().await else {
            return Ok(());
        };
        m.stopping.store(true, Ordering::SeqCst);
        let mut running = m.running.subscribe();
        if let Some(p) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
        }
        // The guard needs the grace period plus one sweep of the same length at most.
        let budget = Duration::from_millis(
            m.cfg.term_grace_ms.saturating_mul(2) + crate::config::HEALTH_PROBE_MS,
        );
        let done = tokio::time::timeout(budget, running.wait_for(|r| !*r)).await;
        *self
            .shared
            .runtime_health
            .write()
            .unwrap_or_else(|p| p.into_inner()) = None;
        match done {
            Ok(_) => Ok(()),
            Err(_) => Err(format!(
                "runtime guard {pid} did not exit within {budget:?}"
            )),
        }
    }

    pub async fn restart(self: &Arc<Self>) -> Result<(), String> {
        if self.managed.is_none() {
            return self.systemctl("restart").await;
        }
        self.stop().await?;
        self.start().await
    }

    /// REQ-PROC-008: stop through the lifecycle owner and report VRAM before and after.
    pub async fn emergency_stop(&self) -> EmergencyReport {
        let before = crate::telemetry::nvidia_smi::vram_used_mb().await;
        let result = self.stop().await;
        let after = crate::telemetry::nvidia_smi::vram_used_mb().await;
        self.shared.log(format!(
            "runtime: EMERGENCY STOP ({}): VRAM {} -> {} MiB",
            self.mode_name(),
            before.map_or("n/a".into(), |v| v.to_string()),
            after.map_or("n/a".into(), |v| v.to_string())
        ));
        EmergencyReport {
            mode: self.mode_name(),
            stopped: result.is_ok(),
            error: result.err(),
            vram_before_mb: before,
            vram_after_mb: after,
        }
    }

    async fn systemctl(&self, verb: &str) -> Result<(), String> {
        let Mode::External { unit } = &self.mode else {
            return Ok(());
        };
        let r = crate::service::systemd::run_scoped(self.scope, "sudo", verb, unit).await;
        self.shared.log(format!(
            "runtime: systemctl {verb} {unit}: {}",
            r.as_ref().map_or_else(|e| e.clone(), |_| "ok".into())
        ));
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-SVC-001/AC1, REQ-SVC-001/AC2
    #[test]
    fn effective_mode_follows_llama_server() {
        let mut c = ConfigV1::default();
        assert!(matches!(effective_mode(&c, "u").0, Mode::External { .. }));
        assert!(effective_mode(&c, "u").1.contains("no llama_server"));
        c.llama_server = Some("/opt/llama-server".into());
        assert_eq!(
            effective_mode(&c, "u").0,
            Mode::Managed {
                binary: PathBuf::from("/opt/llama-server")
            }
        );
        c.runtime_process_mode = Some(ProcessMode::External);
        assert!(matches!(effective_mode(&c, "u").0, Mode::External { .. }));
    }

    /// Verifies: REQ-SEC-009/AC1
    #[test]
    fn managed_args_mirror_the_router_launcher_on_loopback() {
        let a = router_args(Some("/p/router.ini"), 8080, "k");
        assert_eq!(
            a,
            [
                "--models-preset",
                "/p/router.ini",
                "--models-max",
                "1",
                "--host",
                "127.0.0.1",
                "--port",
                "8080",
                "--api-key",
                "k"
            ]
        );
    }
}
