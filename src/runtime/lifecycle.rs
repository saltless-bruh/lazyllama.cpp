//! `Runtime`: who owns the runtime (REQ-SVC-001). Managed: the daemon, through `Instances`.
//! External: systemd, through `service/`; the daemon then spawns nothing.
use super::backend::Backend;
use super::external::External;
use super::helper_instances;
use super::instances::{Instances, MainCfg, ResidentUnit};
use super::llama_cpp::LlamaCpp;
use super::on_request::start_profile;
use super::process::Spawner;
use super::stop_mark::STOPPED_MEANWHILE;
use super::{EmergencyReport, Mode, env};
use crate::config::ConfigV2;
use crate::daemon::server::Shared;
use crate::events::Event;
use crate::proxy::{KeyGate, UpstreamState};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, watch};

pub struct ManagedCfg {
    pub config: ConfigV2,
    /// The runtime the daemon starts: `daemon.default_runtime`, else the only one.
    pub runtime_id: String,
    pub router_ini: Option<String>,
    /// Where generated presets go.
    pub state_dir: PathBuf,
    pub port: u16,
    pub api_key: String,
    /// 0600 file holding `api_key`, passed to the runtime.
    pub key_file: PathBuf,
    pub term_grace_ms: u64,
}

pub struct Runtime {
    pub mode: Mode,
    /// External mode: where the unit lives (user or system manager).
    pub scope: crate::service::systemd::Scope,
    managed: Option<(Arc<Instances>, String)>,
    external: Option<Arc<External>>,
    shared: Arc<Shared>,
}

impl Runtime {
    pub fn external(
        unit: String,
        scope: crate::service::systemd::Scope,
        shared: Arc<Shared>,
        config: ConfigV2,
    ) -> Arc<Runtime> {
        let external = Arc::new(External::new(unit.clone(), config, env::daemon_env()));
        Arc::new(Runtime {
            mode: Mode::External { unit },
            scope,
            managed: None,
            external: Some(external),
            shared,
        })
    }

    pub fn managed(cfg: ManagedCfg, shared: Arc<Shared>) -> std::io::Result<Arc<Runtime>> {
        let binary = cfg
            .config
            .runtimes
            .get(&cfg.runtime_id)
            .map(|r| r.server.clone())
            .ok_or_else(|| std::io::Error::other("the default runtime is not configured"))?;
        let spawner = Spawner::start()?;
        let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
        for (id, def) in &cfg.config.runtimes {
            backends.insert(
                id.clone(),
                Arc::new(
                    LlamaCpp::new(
                        id,
                        def.server.clone(),
                        // /proc/self/exe still runs this program after `cargo install` replaced the file.
                        PathBuf::from("/proc/self/exe"),
                        spawner.clone(),
                        cfg.term_grace_ms,
                    )
                    .map_err(std::io::Error::other)?,
                ),
            );
        }
        let instances = Instances::new(
            cfg.config,
            backends,
            env::daemon_env(),
            MainCfg {
                port: cfg.port,
                router_ini: cfg.router_ini,
                state_dir: cfg.state_dir,
                key_file: cfg.key_file,
                api_key: cfg.api_key,
            },
            shared.clone(),
        )
        .map_err(std::io::Error::other)?;
        Ok(Arc::new(Runtime {
            mode: Mode::Managed { binary },
            scope: crate::service::systemd::Scope::User,
            managed: Some((instances, cfg.runtime_id)),
            external: None,
            shared,
        }))
    }

    /// Managed mode: the instances a switch drives. `None` in external mode.
    pub fn instances(&self) -> Option<Arc<Instances>> {
        self.managed.as_ref().map(|(i, _)| i.clone())
    }

    /// Managed mode: `true` while the runtime answers `/health`. The proxy waits on it, so a
    /// request that arrives while the runtime starts waits instead of failing.
    pub fn ready_rx(&self) -> Option<watch::Receiver<UpstreamState>> {
        self.managed.as_ref().map(|(i, _)| i.ready_rx())
    }

    /// The gate of a wait that sends the upstream key; always open in external mode.
    pub fn key_gate(&self) -> KeyGate {
        self.managed
            .as_ref()
            .map(|(i, _)| i.key_gate())
            .unwrap_or_default()
    }

    /// Managed mode: the models the daemon loaded (shared with the proxy and the hot-swap).
    pub fn loaded_models(&self) -> Option<super::router::LoadedModels> {
        self.managed.as_ref().map(|(i, _)| i.loaded_models())
    }

    /// External mode: the configured binary, probed on demand. `None` in managed mode.
    pub fn external_probe(&self) -> Option<Arc<External>> {
        self.external.clone()
    }

    /// The fingerprint of the runtime the daemon runs, or why there is none (REQ-RT-007/AC1).
    /// External mode: of the configured binary, probed on first need (REQ-RT-019/AC1).
    pub async fn fingerprint(&self) -> Result<super::fingerprint::Fingerprint, String> {
        match (&self.managed, &self.external) {
            (Some((i, _)), _) => i
                .last_fingerprint()
                .ok_or_else(|| "no runtime has been started yet".to_string()),
            (None, Some(e)) => e.fingerprint().await,
            (None, None) => Err("no runtime in this daemon".to_string()),
        }
    }

    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Managed { .. } => "managed",
            Mode::External { .. } => "external",
        }
    }

    /// Managed mode, at the daemon start: start the runtime and the helpers, and wait for
    /// neither. Helper keys go to `key_dir`.
    pub fn start_in_background(self: &Arc<Self>, key_dir: &Path, tx: &mpsc::Sender<Event>) {
        let Some(i) = self.instances() else {
            return;
        };
        let r = self.clone();
        tokio::spawn(async move { r.start_or_wait().await });
        helper_instances::start_all(&i, key_dir, tx, Default::default());
    }

    /// The start of the daemon. A runtime with no router and no `preload_profile` of its own
    /// is left to the first request (REQ-DMN-012/AC1); so is one with it, which the preload
    /// makes, so that the oracle is asked first. A runtime that cannot be probed is started,
    /// and the start says why. A stop at any time from here on wins: nothing is started.
    async fn start_or_wait(self: &Arc<Self>) {
        let Some((i, runtime)) = &self.managed else {
            // ignored: start() logs every failure itself
            let _ = self.start().await;
            return;
        };
        let stop = i.stop_signal();
        match i.runtime_facts(runtime).await {
            Ok(f) if !f.caps.has("native_router") => {
                i.await_request(runtime, &stop).await;
                return;
            }
            Ok(_) => i.facts.hand_to_next_start(runtime),
            Err(_) => {}
        }
        if let Ok((i, unit)) = self.unit_to_start().await {
            // ignored: the start logs and records every failure itself
            let _ = i.start_unless(unit, &stop).await;
        }
    }

    /// Managed: start the guard and the runtime, then watch health. External: `systemctl start`.
    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        if self.managed.is_none() {
            return self.systemctl("start").await;
        }
        let (i, unit) = self.unit_to_start().await?;
        i.start_main(unit)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Managed mode: what a start runs. A runtime with no router needs a profile: the last
    /// one, else the one `start_profile` gives.
    async fn unit_to_start(&self) -> Result<(&Arc<Instances>, ResidentUnit), String> {
        let Some((i, runtime)) = &self.managed else {
            return Err("external mode: systemd starts the runtime".into());
        };
        // the last unit, built again: its env and hash follow the current config
        let last = i.last_unit().and_then(|u| {
            i.unit_for(&u.runtime, u.profile.as_deref())
                .or_else(|_| i.unit_for(&u.runtime, None))
                .ok()
        });
        let unit = match last {
            Some(u) => u,
            None => i.unit_for(runtime, None).map_err(|e| e.to_string())?,
        };
        if unit.profile.is_some() {
            return Ok((i, unit));
        }
        let facts = i.runtime_facts(&unit.runtime).await;
        let single = facts.is_ok_and(|f| !f.caps.has("native_router"));
        match start_profile(&i.config(), &unit.runtime).filter(|_| single) {
            Some(id) => i
                .unit_for(&unit.runtime, Some(&id))
                .map(|u| (i, u))
                .map_err(|e| e.to_string()),
            // refused here while a request could still start it: a refused start ends no wait
            None if single && i.awaits_request() => Err(format!(
                "runtime {:?} has no router and more than one served profile or none: apply one \
                 (`lazyllama profile apply <id>`), or ask for one",
                unit.runtime
            )),
            None => Ok((i, unit)),
        }
    }

    /// Managed: SIGTERM the guard (it ends the group, SIGKILL after grace) and wait for it.
    /// External: `systemctl stop`.
    pub async fn stop(&self) -> Result<(), String> {
        let Some((i, _)) = &self.managed else {
            return self.systemctl("stop").await;
        };
        i.cancel_switches();
        i.stop_main().await.map_err(|e| e.to_string())?;
        i.show_stopped().await;
        Ok(())
    }

    /// A stop that comes after the restart began wins: the restart then starts nothing.
    pub async fn restart(self: &Arc<Self>) -> Result<(), String> {
        self.restart_since(None).await
    }

    /// `restart` for a client that confirmed it at `mark`: after a later stop it is refused
    /// with `STOPPED_MEANWHILE`, and nothing changes.
    pub async fn restart_since(self: &Arc<Self>, mark: Option<&str>) -> Result<(), String> {
        let Some((i, _)) = &self.managed else {
            return self.systemctl("restart").await;
        };
        // a restart that would be refused changes nothing, not the wait for a request either
        if i.awaits_request() {
            self.unit_to_start().await?;
        }
        // our own stop: only a later one is seen
        let stop = i.cancel_switches_since(mark).ok_or(STOPPED_MEANWHILE)?;
        i.stop_main().await.map_err(|e| e.to_string())?;
        let (i, unit) = self.unit_to_start().await?;
        match i.restart_unless(unit, &stop).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("cancelled: the operator stopped or restarted the runtime".into()),
            Err(e) => Err(e.to_string()),
        }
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
        if verb != "stop" && self.shared.stopping.load(Ordering::SeqCst) {
            return Err(format!("the daemon is stopping: the unit is not {verb}ed"));
        }
        let r = crate::service::systemd::run_scoped(self.scope, "sudo", verb, unit).await;
        self.shared.log(format!(
            "runtime: systemctl {verb} {unit}: {}",
            r.as_ref().map_or_else(|e| e.clone(), |_| "ok".into())
        ));
        if r.is_ok() && verb != "start" {
            self.shared.resident.end();
        }
        r
    }
}
