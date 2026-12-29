//! The resident unit of a runtime and a profile (REQ-RT-020/AC1): which backend runs it, and
//! the env it would run with.
use super::backend::{Backend, StartError};
use super::capability::CapabilitySet;
use super::instances::{Instances, ResidentUnit};
use super::resolved::effective_env;
use crate::config::ConfigV2;
use std::sync::Arc;

impl Instances {
    /// The unit for `runtime` and `profile`, with the hash of the env they would run with.
    pub fn unit_for(
        &self,
        runtime: &str,
        profile: Option<&str>,
    ) -> Result<ResidentUnit, StartError> {
        self.unit_in(&self.config(), runtime, profile)
    }

    /// As `unit_for`, on a config that is not the running one yet.
    pub(super) fn unit_in(
        &self,
        cfg: &ConfigV2,
        runtime: &str,
        profile: Option<&str>,
    ) -> Result<ResidentUnit, StartError> {
        let (_, env_hash) = self.env_of(cfg, runtime, profile)?;
        Ok(ResidentUnit {
            runtime: runtime.into(),
            env_hash,
            profile: profile.map(String::from),
        })
    }

    /// The backend of `runtime`, for the server file the running config names: a reload or a
    /// promotion that moved it takes effect at the next probe or start.
    pub(super) fn backend(&self, runtime: &str) -> Option<Arc<dyn Backend>> {
        let have = self.backends.get(runtime)?;
        let config = self.config();
        let moved = config
            .runtimes
            .get(runtime)
            .filter(|def| def.server != have.executable())
            .and_then(|def| have.rebound(&def.server));
        Some(moved.unwrap_or_else(|| have.clone()))
    }

    /// `backend`, for work that cannot go on without one.
    pub(crate) fn backend_of(&self, runtime: &str) -> Result<Arc<dyn Backend>, StartError> {
        self.backend(runtime).ok_or_else(|| {
            StartError::Unit(format!(
                "runtime {runtime:?} was added by a config reload: restart the daemon to use it"
            ))
        })
    }

    /// One line per `LLAMA_ARG_*` variable of a start that the help lists for no option: it is
    /// passed on, and llama.cpp may ignore it (INV-03). The value is never written. Ambient
    /// variables of this kind do not reach a runtime, so each one here is from the config.
    pub(super) fn warn_unlisted_env(
        &self,
        runtime: &str,
        env: &super::env::EffectiveEnv,
        caps: &CapabilitySet,
    ) {
        let unlisted = env
            .vars()
            .keys()
            .filter(|n| n.starts_with("LLAMA_ARG_") && caps.preset_key(n).is_none());
        for name in unlisted {
            self.shared.log(format!(
                ">>> ENV: {name} is not listed by the help of runtime {runtime:?}: it is passed \
                 on, and the runtime may ignore it"
            ));
        }
    }

    pub(super) fn env_of(
        &self,
        cfg: &ConfigV2,
        runtime: &str,
        profile: Option<&str>,
    ) -> Result<(super::env::EffectiveEnv, [u8; 32]), StartError> {
        let p = match profile {
            Some(id) => Some(
                cfg.profiles
                    .get(id)
                    .ok_or_else(|| StartError::Unit(format!("unknown profile {id:?}")))?,
            ),
            None => None,
        };
        let (env, warnings) = effective_env(cfg, &self.daemon_env, runtime, p)
            .map_err(|e| StartError::Unit(e.to_string()))?;
        let mut seen = self.warned.lock().unwrap_or_else(|p| p.into_inner());
        for w in warnings {
            if seen.insert(w.clone()) {
                self.shared.log(format!(">>> ENV: {w}"));
            }
        }
        let hash = env.hash();
        Ok((env, hash))
    }
}
