//! The command line of the main instance: router mode when the runtime has a router
//! (REQ-RT-022/AC1), single-model mode when it has none (REQ-RT-009/AC2). What the runtime can
//! do is read from its own probed capabilities (INV-02, REQ-RT-003).
use super::backend::StartError;
use super::capability::{self, CapabilitySet};
use super::env::{self, EffectiveEnv};
use super::fingerprint::{self, Fingerprint};
use super::instances::{Instances, ResidentUnit};
use super::launch::{router_args, single_model_args};
use super::preset::{self, PresetEntry, PresetFormat};
use super::resolved::ResolvedArgs;
use super::validate::{self, ServeMode};
use std::ffi::OsString;

impl Instances {
    /// What the runtime of `unit` can do: its probed capabilities, then the runtime's
    /// `capability_overrides`. A runtime that cannot be probed is not started, and the reason
    /// goes into the start error.
    async fn capabilities(
        &self,
        unit: &ResidentUnit,
        exe: &std::path::Path,
        env: &EffectiveEnv,
    ) -> Result<(CapabilitySet, Option<Fingerprint>), StartError> {
        let def = self.cfg.runtimes.get(&unit.runtime);
        let trace = def.and_then(|d| d.moe_trace.as_deref());
        let bench = def.and_then(|d| d.bench.as_deref());
        let mut caps = capability::probe(exe, env, bench, trace)
            .await
            .map_err(|e| {
                StartError::Unit(format!("runtime {:?} cannot be probed: {e}", unit.runtime))
            })?;
        let Some(d) = def else {
            return Ok((caps, None));
        };
        caps.apply_overrides(&d.capability_overrides)
            .map_err(|e| StartError::Unit(format!("runtime {:?}: {e}", unit.runtime)))?;
        // Published before validation, so a start that validation refuses still lets
        // `/v1/status` say why (REQ-PRX-014/AC2).
        self.shared
            .capabilities
            .publish(&unit.runtime, caps.clone());
        let fp = fingerprint::compute(&unit.runtime, d, caps.clone()).await;
        Ok((caps, Some(fp)))
    }

    /// The runtime's arguments for `unit`, and a note for the log.
    pub(super) async fn plan_argv(
        &self,
        unit: &ResidentUnit,
        env: &EffectiveEnv,
    ) -> Result<(Vec<OsString>, Option<Fingerprint>), StartError> {
        let backend = self
            .backends
            .get(&unit.runtime)
            .ok_or_else(|| StartError::Unit(format!("unknown runtime {:?}", unit.runtime)))?;
        let (caps, fingerprint) = self.capabilities(unit, backend.executable(), env).await?;
        let key_file = self.main_cfg.key_file.to_string_lossy().into_owned();
        let port = self.main_cfg.port;
        let argv = if caps.has("native_router") {
            let ini = self.router_preset(unit, &caps)?;
            router_args(ini.as_deref(), port, &key_file, caps.has("no_autoload"))
        } else {
            self.shared.log(format!(
                ">>> RUNTIME: {} has no router (--models-preset, --models-max): single-model mode",
                unit.runtime
            ));
            let id = unit.profile.as_deref().ok_or_else(|| {
                StartError::Unit(format!(
                    "runtime {:?} has no router, so a profile must say which model to serve",
                    unit.runtime
                ))
            })?;
            let p = self
                .cfg
                .profiles
                .get(id)
                .ok_or_else(|| StartError::Unit(format!("unknown profile {id:?}")))?;
            let args = validate::profile(p, &caps, ServeMode::Single)?;
            single_model_args(&p.model.to_string_lossy(), id, &args.args, port, &key_file)
        };
        if caps.has("native_router") && !caps.has("no_autoload") {
            self.shared.log(format!(
                ">>> RUNTIME: {} does not list --no-models-autoload: a request can load a model",
                unit.runtime
            ));
        }
        Ok((argv.into_iter().map(Into::into).collect(), fingerprint))
    }

    /// The preset file for router mode. A `router_ini` in the config is the operator's own
    /// file until `config migrate` (T4.6) turns it into profiles: it is passed on and never
    /// written. Otherwise the preset is generated from the profiles of this env group into the
    /// state dir (DEC-04). `None`: no profile, so the router starts with no preset.
    fn router_preset(
        &self,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
    ) -> Result<Option<String>, StartError> {
        if let Some(ini) = &self.main_cfg.router_ini {
            return Ok(Some(ini.clone()));
        }
        let mut resolved: Vec<(String, std::path::PathBuf, ResolvedArgs)> = Vec::new();
        for (id, p) in &self.cfg.profiles {
            if p.runtime != unit.runtime {
                continue;
            }
            let Ok((env, _)) =
                super::resolved::effective_env(&self.cfg, &self.daemon_env, &unit.runtime, Some(p))
            else {
                continue;
            };
            if env.hash() != unit.env_hash {
                continue; // another env group: it gets its own preset and its own start
            }
            // A setting the runtime cannot take, or the preset cannot carry, is an error that
            // names it, never a silent drop (REQ-RT-008). Nothing has been started yet.
            let a = validate::profile(p, caps, ServeMode::Router).map_err(|mut e| {
                for reason in &mut e.reasons {
                    *reason = format!("profile {id:?}: {reason}");
                }
                e
            })?;
            resolved.push((id.clone(), p.model.clone(), a));
        }
        if resolved.is_empty() {
            return Ok(None);
        }
        let entries: Vec<PresetEntry<'_>> = resolved
            .iter()
            .map(|(id, model, args)| PresetEntry { id, model, args })
            .collect();
        let globals: Vec<(String, String)> = self
            .cfg
            .runtimes
            .get(&unit.runtime)
            .map(|r| r.preset_globals.clone().into_iter().collect())
            .unwrap_or_default();
        let text = preset::render(PresetFormat::UPSTREAM_ROUTER, &entries, &globals)
            .map_err(|e| StartError::Unit(format!("cannot build the preset: {e}")))?;
        let path = preset::write(
            &self.main_cfg.state_dir,
            &unit.runtime,
            &env::hex(&unit.env_hash),
            &text,
        )?;
        self.shared
            .log(format!(">>> RUNTIME: preset written to {}", path.display()));
        Ok(Some(path.to_string_lossy().into_owned()))
    }
}
