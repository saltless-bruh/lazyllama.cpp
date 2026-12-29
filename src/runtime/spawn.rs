//! Starting the main instance (REQ-RT-020/AC1): end what runs, then spawn the unit under its
//! guard and record what it was started with.
use super::backend::StartError;
use super::instances::{Instances, MainInstance, ResidentUnit};
use super::launch::LaunchSpec;
use super::pinned::Pinned;
use crate::config::ConfigV2;
use crate::daemon::state::{DaemonState, Input};
use crate::proxy::UpstreamState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

impl Instances {
    /// End what runs in `slot` and start `unit`, both under one reading of the config taken
    /// before anything is stopped: a reload during the drain cannot turn the stop into a refusal.
    pub(super) async fn replace_locked(
        self: &Arc<Self>,
        slot: &mut Option<MainInstance>,
        unit: ResidentUnit,
        pin: Option<&Pinned>,
    ) -> Result<u32, StartError> {
        self.refuse_beside_scratch()?;
        self.end_wait();
        let cfg = self.config();
        let (env, hash) = self.env_of(&cfg, &unit.runtime, unit.profile.as_deref())?;
        if hash != unit.env_hash {
            let msg =
                "the unit's env hash does not match the config; build the unit again".to_string();
            if slot.is_none() {
                self.start_failed(&msg);
            }
            return Err(StartError::Unit(msg));
        }
        self.end_locked(slot).await?;
        self.spawn_locked(slot, unit, env, &cfg, pin).await
    }

    async fn spawn_locked(
        self: &Arc<Self>,
        slot: &mut Option<MainInstance>,
        unit: ResidentUnit,
        env: super::env::EffectiveEnv,
        cfg: &ConfigV2,
        pin: Option<&Pinned>,
    ) -> Result<u32, StartError> {
        if self.shared.stopping.load(Ordering::SeqCst) {
            return Err(StartError::Unit("the daemon is stopping".into()));
        }
        let backend = self
            .backend_at(&unit.runtime, pin.map(|p| p.executable.as_path()))
            .ok_or_else(|| StartError::Unit(format!("unknown runtime {:?}", unit.runtime)))?;
        if self.shared.state() == DaemonState::Crashed {
            self.shared.apply(Input::ManualStart);
        }
        let port = self.main_cfg.port;
        if let Err(holder) = super::health::port_free(port).await {
            let err = StartError::PortHeld {
                port,
                holder: holder.map_or_else(|| "an unknown process".into(), |p| format!("pid {p}")),
            };
            self.start_failed(&err.to_string());
            return Err(err);
        }
        // the same file runs as before, so it is not probed again with settings that may have
        // changed since (REQ-RT-006); a file with other bytes is probed and reported as it is
        let known = match pin {
            Some(p) if p.intact().await => Some(p),
            _ => None,
        };
        let planned = self
            .plan_argv(&unit, &env, cfg, backend.as_ref(), known)
            .await;
        let (argv, caps, fingerprint) = match planned {
            Ok(a) => a,
            Err(e) => {
                self.start_failed(&e.to_string());
                return Err(e);
            }
        };
        let spec = LaunchSpec {
            argv: argv.clone(),
            env,
            port,
            log_tag: "runtime".into(),
            on_line: self.line_sink(caps.clone()),
        };
        let running = match backend.start(&spec).await {
            Ok(r) => r,
            Err(e) => {
                self.start_failed(&e.to_string());
                return Err(e);
            }
        };
        let pid = running.pid();
        let stopping = Arc::new(AtomicBool::new(false));
        self.ready.send_replace(UpstreamState::Starting);
        self.baseline_pending.store(true, Ordering::SeqCst);
        // a build that is not probed again keeps the overrides it was probed with
        let mut def = cfg.runtimes.get(&unit.runtime).cloned();
        if let (Some(def), Some(known)) = (def.as_mut(), known) {
            def.capability_overrides = known.overrides.clone();
        }
        let overrides = def.as_ref().map(|d| d.capability_overrides.clone());
        let held = self.held_profiles(cfg, &unit, &caps);
        self.shared.identity.started(
            &unit.runtime,
            backend.executable(),
            fingerprint.clone(),
            running.clone(),
            def,
            held,
        );
        self.pin(super::pinned::Pinned {
            runtime: unit.runtime.clone(),
            executable: backend.executable().to_path_buf(),
            argv,
            overrides: overrides.unwrap_or_default(),
            caps,
            fingerprint: fingerprint.clone(),
            running: running.clone(),
            api: Default::default(),
        });
        *self.last_unit.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((unit.clone(), fingerprint));
        self.watch(&backend, &running, &stopping);
        self.shared.log(format!(
            "runtime: started (guard pid {pid}) on 127.0.0.1:{port} as {}",
            unit.runtime
        ));
        *slot = Some(MainInstance {
            unit,
            running,
            stopping,
            applied: None,
        });
        Ok(pid)
    }
}
