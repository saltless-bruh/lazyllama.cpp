//! The command line of the main instance: router mode when the runtime has a router
//! (REQ-RT-022/AC1), single-model mode when it has none (REQ-RT-009/AC2). What the runtime can
//! do is read from its own probed capabilities (INV-02, REQ-RT-003).
use super::backend::{Backend, CapabilityProbeError, StartError};
use super::capability::CapabilitySet;
use super::env::{self, EffectiveEnv};
use super::fingerprint::Fingerprint;
use super::instances::{Instances, ResidentUnit};
use super::launch::{router_args, single_model_args};
use super::pinned::Pinned;
use super::preset::{self, PresetEntry, PresetFormat};
use super::resolved::ResolvedArgs;
use super::validate::{self, ServeMode};
use crate::config::{ConfigV2, Profile};
use crate::daemon::runtime_identity::{EnvGroup, HeldProfiles};
use std::ffi::OsString;

impl Instances {
    /// What the runtime of `unit` can do, and which build it is, both asked of `backend`. A
    /// runtime that cannot be probed is not started, and the reason goes into the start error.
    pub(super) async fn capabilities(
        &self,
        backend: &dyn Backend,
        env: &EffectiveEnv,
        cfg: &ConfigV2,
    ) -> Result<(CapabilitySet, Option<Fingerprint>), StartError> {
        let runtime = backend.id();
        let def = cfg.runtimes.get(runtime);
        let caps = backend.capabilities(env, def).await.map_err(|e| {
            StartError::Unit(match e {
                CapabilityProbeError::Probe(e) => {
                    format!("runtime {runtime:?} cannot be probed: {e}")
                }
                CapabilityProbeError::Override(e) => format!("runtime {runtime:?}: {e}"),
            })
        })?;
        let Some(d) = def else {
            return Ok((caps, None));
        };
        let fp = backend.fingerprint(d, &caps).await;
        if backend.executable() == d.server {
            self.remember_facts(runtime, &caps, &fp);
        }
        Ok((caps, Some(fp)))
    }

    /// The runtime's arguments for `unit`, and a note for the log.
    pub(super) async fn plan_argv(
        &self,
        unit: &ResidentUnit,
        env: &EffectiveEnv,
        cfg: &ConfigV2,
        backend: &dyn Backend,
        pin: Option<&Pinned>,
    ) -> Result<(Vec<OsString>, CapabilitySet, Option<Fingerprint>), StartError> {
        let (caps, fingerprint) = match pin {
            Some(p) => (p.caps.clone(), p.fingerprint.clone()),
            None => match cfg
                .runtimes
                .get(&unit.runtime)
                .and_then(|d| self.facts.take_handed(&unit.runtime, d))
            {
                // the daemon's start looked at this build just now
                Some(f) => (f.caps, Some(f.fingerprint)),
                None => self.capabilities(backend, env, cfg).await?,
            },
        };
        // Published before validation, so a start that validation refuses still lets
        // `/v1/status` say why (REQ-PRX-014/AC2).
        self.shared
            .capabilities
            .publish(&unit.runtime, caps.clone());
        // the runtime's own settings and the env of this unit, before anything is written
        self.check_unit_settings(cfg, unit, &caps)?;
        self.warn_unlisted_env(&unit.runtime, env, &caps);
        let ini = if caps.has("native_router") {
            self.router_preset(cfg, unit, &caps).await?
        } else {
            self.shared.log(format!(
                ">>> RUNTIME: {} has no router (--models-preset, --models-max): single-model mode",
                unit.runtime
            ));
            None
        };
        let argv = self.argv_for(cfg, unit, &caps, ini.as_deref())?;
        if caps.has("native_router") && !caps.has("no_autoload") {
            self.shared.log(format!(
                ">>> RUNTIME: {} does not list --no-models-autoload: a request can load a model",
                unit.runtime
            ));
        }
        Ok((argv, caps, fingerprint))
    }

    /// The arguments of `unit` on a runtime with `caps`: router mode with the preset `ini`,
    /// else the unit's one model. Nothing is written.
    pub(super) fn argv_for(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
        ini: Option<&str>,
    ) -> Result<Vec<OsString>, StartError> {
        let key_file = self.main_cfg.key_file.to_string_lossy().into_owned();
        let port = self.main_cfg.port;
        let argv = if caps.has("native_router") {
            router_args(ini, port, &key_file, caps.has("no_autoload"))
        } else {
            let id = unit.profile.as_deref().ok_or_else(|| {
                StartError::Unit(format!(
                    "runtime {:?} has no router, so a profile must say which model to serve",
                    unit.runtime
                ))
            })?;
            let p = cfg
                .profiles
                .get(id)
                .cloned()
                .ok_or_else(|| StartError::Unit(format!("unknown profile {id:?}")))?;
            let def = cfg.runtimes.get(&unit.runtime);
            let backend = self.backend_of(&unit.runtime)?;
            let args = backend.validate_profile(&p, def, caps, ServeMode::Single)?;
            single_model_args(&p.model.to_string_lossy(), id, &args.args, port, &key_file)
        };
        Ok(argv.into_iter().map(Into::into).collect())
    }

    /// What reaches the process of `unit` whatever the profiles of its group say: the env it
    /// is started with and the runtime's preset globals, judged as a profile's settings are.
    fn check_unit_settings(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<(), StartError> {
        let mode = match (caps.has("native_router"), &self.main_cfg.router_ini) {
            (true, None) => ServeMode::Router,
            _ => ServeMode::Single, // no generated preset: the globals reach nothing
        };
        let profile = unit.profile.as_deref().and_then(|id| cfg.profiles.get(id));
        let process_env = profile
            .filter(|p| p.runtime == unit.runtime)
            .map(|p| p.process_env.clone())
            .unwrap_or_default();
        let def = cfg.runtimes.get(&unit.runtime);
        validate::runtime_settings(def, process_env, caps, mode)?;
        Ok(())
    }

    /// The profiles of the unit's env group. A profile whose env cannot be built is in none.
    pub(super) fn group_members<'a>(
        &'a self,
        cfg: &'a ConfigV2,
        unit: &'a ResidentUnit,
    ) -> impl Iterator<Item = (&'a String, &'a Profile)> {
        cfg.profiles.iter().filter(move |(_, p)| {
            p.runtime == unit.runtime
                && super::resolved::effective_env(cfg, &self.daemon_env, &unit.runtime, Some(p))
                    // another env group gets its own preset and its own start
                    .is_ok_and(|(env, _)| env.hash() == unit.env_hash)
        })
    }

    /// The profiles of the unit's env group, each resolved against `caps`. A setting the
    /// runtime cannot take, or the preset cannot carry, is an error that names it, never a
    /// silent drop (REQ-RT-008). Nothing is written or started here.
    fn group_args(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<Vec<(String, std::path::PathBuf, ResolvedArgs)>, StartError> {
        let mut resolved = Vec::new();
        for (id, p) in self.group_members(cfg, unit) {
            let def = cfg.runtimes.get(&unit.runtime);
            let backend = self.backend_of(&unit.runtime)?;
            let checked = backend.validate_profile(p, def, caps, ServeMode::Router);
            let a = checked.map_err(|mut e| {
                for reason in &mut e.reasons {
                    *reason = format!("profile {id:?}: {reason}");
                }
                e
            })?;
            resolved.push((id.clone(), p.model.clone(), a));
        }
        Ok(resolved)
    }

    /// The profiles that a start of `unit` from `cfg` gives its process (REQ-CFG-011/AC3).
    /// `None`: a router with the operator's own preset, which is not made from profiles.
    pub(super) fn held_profiles(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Option<HeldProfiles> {
        if !caps.has("native_router") {
            let id = unit.profile.as_ref()?;
            let profile = cfg.profiles.get(id)?.clone();
            return Some(HeldProfiles {
                profiles: [(id.clone(), profile)].into(),
                group: None,
            });
        }
        if self.main_cfg.router_ini.is_some() {
            return None;
        }
        Some(HeldProfiles {
            profiles: self
                .group_members(cfg, unit)
                .map(|(id, p)| (id.clone(), p.clone()))
                .collect(),
            group: Some(EnvGroup {
                daemon_env: self.daemon_env.clone(),
                env_hash: unit.env_hash,
            }),
        })
    }

    /// Check what a start of `unit` would check, without writing or starting anything: the
    /// profiles of its env group in router mode, the one profile in single-model mode. A switch
    /// calls this before it stops the runtime that runs now (REQ-PROF-005/AC1).
    pub(super) fn preflight_unit(
        &self,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<(), StartError> {
        self.preflight_with(&self.config(), unit, caps)
    }

    /// As `preflight_unit`, on a config that is not the running one yet.
    pub(super) fn preflight_with(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<(), StartError> {
        self.check_unit_settings(cfg, unit, caps)?;
        if caps.has("native_router") {
            if self.main_cfg.router_ini.is_none() {
                self.group_args(cfg, unit, caps)?;
            }
            return Ok(());
        }
        let id = unit.profile.as_deref().ok_or_else(|| {
            StartError::Unit(format!(
                "runtime {:?} has no router, so a profile must say which model to serve",
                unit.runtime
            ))
        })?;
        let p = cfg
            .profiles
            .get(id)
            .cloned()
            .ok_or_else(|| StartError::Unit(format!("unknown profile {id:?}")))?;
        let def = cfg.runtimes.get(&unit.runtime);
        self.backend_of(&unit.runtime)?
            .validate_profile(&p, def, caps, ServeMode::Single)?;
        Ok(())
    }

    /// Write the preset of the unit's env group again (a model-scope value changed). Returns
    /// whether a file was written: the operator's own `router_ini` is never rewritten.
    pub async fn rewrite_preset(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<bool, StartError> {
        if self.main_cfg.router_ini.is_some() {
            return Ok(false);
        }
        Ok(self.router_preset(cfg, unit, caps).await?.is_some())
    }

    /// The preset file for router mode. A `router_ini` in the config is the operator's own
    /// file until `config migrate` (T4.6) turns it into profiles: it is passed on and never
    /// written. Otherwise the preset is generated from the profiles of this env group into the
    /// state dir (DEC-04). `None`: no profile, so the router starts with no preset.
    pub(super) async fn router_preset(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<Option<String>, StartError> {
        if let Some(ini) = &self.main_cfg.router_ini {
            return Ok(Some(ini.clone()));
        }
        let Some(text) = self.preset_text(cfg, unit, caps)? else {
            return Ok(None);
        };
        let hash = env::hex(&unit.env_hash);
        let dir = &self.main_cfg.state_dir;
        let path = preset::write_off_worker(dir, &unit.runtime, &hash, &text).await?;
        self.shared
            .log(format!(">>> RUNTIME: preset written to {}", path.display()));
        Ok(Some(path.to_string_lossy().into_owned()))
    }

    /// The preset that the profiles of this env group give; `None` when there are none.
    pub(super) fn preset_text(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<Option<String>, StartError> {
        let resolved = self.group_args(cfg, unit, caps)?;
        if resolved.is_empty() {
            return Ok(None);
        }
        let entries: Vec<PresetEntry<'_>> = resolved
            .iter()
            .map(|(id, model, args)| PresetEntry { id, model, args })
            .collect();
        let globals: Vec<(String, String)> = cfg
            .runtimes
            .get(&unit.runtime)
            .map(|r| r.preset_globals.clone().into_iter().collect())
            .unwrap_or_default();
        preset::render(PresetFormat::UPSTREAM_ROUTER, &entries, &globals)
            .map(Some)
            .map_err(|e| StartError::Unit(format!("cannot build the preset: {e}")))
    }
}
