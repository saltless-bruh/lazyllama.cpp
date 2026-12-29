//! The llama.cpp backend: starts any llama.cpp build under a `lazyllama runtime-guard`, which
//! owns the process tree (see `guard.rs`). The guard and its runtime get exactly the hermetic
//! env of the launch spec (REQ-RT-021) and signals go to exact PIDs only (INV-09).
use super::backend::{
    Backend, BoxFuture, CapabilityProbeError, Health, Running, StartError, StopError,
};
use super::capability::{self, CapabilitySet};
use super::env::EffectiveEnv;
use super::fingerprint::{self, Fingerprint};
use super::launch::{LaunchSpec, LineSink};
use super::process::Spawner;
use super::resolved::ResolvedArgs;
use super::validate::{self, CapabilityError, ServeMode};
use super::{guard, health};
use crate::config::{Profile, RuntimeDef};
use rustix::process::Pid;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
use tokio::sync::watch;

pub struct LlamaCpp {
    id: String,
    executable: PathBuf,
    /// The program that runs `runtime-guard`: this program (`/proc/self/exe`) in the daemon.
    guard_exe: PathBuf,
    spawner: Spawner,
    term_grace_ms: u64,
    http: reqwest::Client,
}

impl LlamaCpp {
    pub fn new(
        id: &str,
        executable: PathBuf,
        guard_exe: PathBuf,
        spawner: Spawner,
        term_grace_ms: u64,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            id: id.to_string(),
            executable,
            guard_exe,
            spawner,
            term_grace_ms,
            http: health::loopback_client()?,
        })
    }

    fn guard_command(&self, spec: &LaunchSpec) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.guard_exe);
        cmd.arg("runtime-guard")
            .args(["--parent", &std::process::id().to_string()])
            .args(["--term-grace-ms", &self.term_grace_ms.to_string()])
            .arg("--")
            .arg(&self.executable)
            .args(&spec.argv)
            .env_clear()
            .envs(spec.env.vars())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        cmd
    }

    /// The most the guard needs after SIGTERM: the grace period, one sweep of the same length,
    /// and a probe.
    fn stop_budget(&self) -> Duration {
        Duration::from_millis(self.term_grace_ms.saturating_mul(2) + crate::config::HEALTH_PROBE_MS)
    }
}

/// The group that a line of the guard names. Never 0 or 1, which a group signal would widen to
/// the caller's group or to every process of the user, and never the daemon's own (INV-09).
fn named_group(line: &str) -> Option<Pid> {
    let n: i32 = line.strip_prefix(guard::GROUP_LINE)?.trim().parse().ok()?;
    // checked first: `from_raw` panics on a negative number
    let group = Pid::from_raw(Some(n).filter(|n| *n > 1)?)?;
    (group != rustix::process::getpgrp()).then_some(group)
}

/// Read one output stream line by line. `group` is given for the guard's own stream only: the
/// group it names is kept for the exit watcher.
fn capture<R>(stream: R, tag: &str, sink: LineSink, group: Option<Arc<Mutex<Option<Pid>>>>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let tag = tag.to_string();
    tokio::spawn(async move {
        let mut lines = tokio::io::BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let (Some(held), Some(named)) = (&group, named_group(&line)) {
                *held.lock().unwrap_or_else(|p| p.into_inner()) = Some(named);
            }
            sink(&tag, &line);
        }
    });
}

/// Did the guard end by its own exit, with its tree ended? 0: it was asked to stop; 2: the
/// runtime exited. A signal, a panic or a failed wait is none of these.
fn ended_its_tree(status: Option<std::process::ExitStatus>) -> bool {
    matches!(status.and_then(|s| s.code()), Some(0 | 2))
}

/// Wait for the guard, then end its process group if the guard did not do so itself: nothing
/// else would (REQ-SVC-002). After a normal end the group number is not the runtime's any
/// more, so nothing is sent to it (INV-09).
fn watch_exit(
    mut child: std::process::Child,
    group: Arc<Mutex<Option<Pid>>>,
    tx: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        let status = tokio::task::spawn_blocking(move || child.wait()).await;
        let normal = ended_its_tree(status.as_ref().ok().and_then(|r| r.as_ref().ok()).copied());
        let named = group.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(pg) = named.filter(|_| !normal) {
            let _ = rustix::process::kill_process_group(pg, rustix::process::Signal::KILL);
        }
        let how = match status {
            Ok(Ok(s)) => s.to_string(),
            Ok(Err(e)) => e.to_string(),
            Err(e) => e.to_string(),
        };
        tx.send_replace(Some(how));
    });
}

impl Backend for LlamaCpp {
    fn id(&self) -> &str {
        &self.id
    }

    fn executable(&self) -> &Path {
        &self.executable
    }

    fn rebound(&self, executable: &Path) -> Option<Arc<dyn Backend>> {
        Some(Arc::new(Self {
            id: self.id.clone(),
            executable: executable.to_path_buf(),
            guard_exe: self.guard_exe.clone(),
            spawner: self.spawner.clone(),
            term_grace_ms: self.term_grace_ms,
            http: self.http.clone(),
        }))
    }

    fn capabilities<'a>(
        &'a self,
        env: &'a EffectiveEnv,
        def: Option<&'a RuntimeDef>,
    ) -> BoxFuture<'a, Result<CapabilitySet, CapabilityProbeError>> {
        Box::pin(async move {
            let trace = def.and_then(|d| d.moe_trace.as_deref());
            let bench = def.and_then(|d| d.bench.as_deref());
            let mut caps = capability::probe(&self.executable, env, bench, trace).await?;
            if let Some(d) = def {
                caps.apply_overrides(&d.capability_overrides)?;
            }
            Ok(caps)
        })
    }

    fn fingerprint<'a>(
        &'a self,
        def: &'a RuntimeDef,
        caps: &'a CapabilitySet,
    ) -> BoxFuture<'a, Fingerprint> {
        Box::pin(async move {
            // of the file that is run, which a pinned restore may not find in the config
            let mut of_exe = def.clone();
            of_exe.server = self.executable.clone();
            fingerprint::compute(&self.id, &of_exe, caps.clone()).await
        })
    }

    fn validate_profile(
        &self,
        p: &Profile,
        def: Option<&RuntimeDef>,
        caps: &CapabilitySet,
        mode: ServeMode,
    ) -> Result<ResolvedArgs, CapabilityError> {
        validate::profile_on(p, def, caps, mode)
    }

    fn start<'a>(&'a self, spec: &'a LaunchSpec) -> BoxFuture<'a, Result<Running, StartError>> {
        Box::pin(async move {
            let mut child = self.spawner.spawn(self.guard_command(spec)).await?;
            let pid = child.id();
            let group = Arc::new(Mutex::new(None));
            let out = child
                .stdout
                .take()
                .and_then(|s| tokio::process::ChildStdout::from_std(s).ok());
            let err = child
                .stderr
                .take()
                .and_then(|s| tokio::process::ChildStderr::from_std(s).ok());
            if let Some(s) = out {
                capture(s, &spec.log_tag, spec.on_line.clone(), Some(group.clone()));
            }
            if let Some(s) = err {
                capture(s, &spec.log_tag, spec.on_line.clone(), None);
            }
            let (tx, rx) = watch::channel(None);
            watch_exit(child, group, tx);
            Ok(Running::new(pid, spec.port, rx))
        })
    }

    fn stop<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Result<(), StopError>> {
        Box::pin(async move {
            if r.exited().is_some() {
                return Ok(());
            }
            if let Some(p) = Pid::from_raw(r.pid() as i32) {
                let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
            }
            let budget = self.stop_budget();
            tokio::time::timeout(budget, r.wait_exit())
                .await
                .map(|_| ())
                .map_err(|_| StopError::Timeout {
                    pid: r.pid(),
                    budget,
                })
        })
    }

    fn health<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Health> {
        Box::pin(async move {
            if let Some(how) = r.exited() {
                return Health::Unhealthy(format!("exited: {how}"));
            }
            match health::probe(&self.http, r.port()).await {
                Ok(()) => Health::Healthy,
                Err(e) => Health::Unhealthy(e),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{guard, named_group};

    #[test]
    fn a_group_that_a_signal_would_widen_is_never_kept() {
        let line = |n: i32| format!("{}{n}", guard::GROUP_LINE);
        let own = rustix::process::getpgrp().as_raw_nonzero().get();
        for n in [-1, 0, 1, own] {
            assert_eq!(named_group(&line(n)), None, "{n}");
        }
        assert_eq!(named_group("llama_server: group 7"), None);
        let other = own.saturating_add(1);
        assert_eq!(
            named_group(&line(other)).map(|p| p.as_raw_nonzero().get()),
            Some(other)
        );
    }
}
