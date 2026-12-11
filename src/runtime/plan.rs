//! The command line of the main instance: router mode when the runtime has a router
//! (REQ-RT-022/AC1), single-model mode when it has none (REQ-RT-009/AC2). What the runtime can
//! do is read from its own `--help` (INV-02); the full capability probe is T4.7.
use super::backend::StartError;
use super::env::{self, EffectiveEnv};
use super::instances::{Instances, ResidentUnit};
use super::launch::{router_args, single_model_args};
use super::preset::{self, PresetEntry, PresetFormat};
use super::resolved::{ResolvedArgs, resolve_args};
use super::router::HelpFlags;
use std::ffi::OsString;
use std::path::Path;
use std::time::Duration;

/// How long `--help` may take; a runtime that does not print it is not started.
const HELP_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `<exe> --help` with the runtime's own env and read the router features.
async fn probe_help(exe: &Path, env: &EffectiveEnv) -> Result<HelpFlags, StartError> {
    let out = tokio::time::timeout(
        HELP_TIMEOUT,
        tokio::process::Command::new(exe)
            .arg("--help")
            .env_clear()
            .envs(env.vars())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| StartError::Unit(format!("{} --help did not answer", exe.display())))?
    .map_err(|e| StartError::Unit(format!("cannot run {} --help: {e}", exe.display())))?;
    // llama-server prints its usage on stdout; older builds print it on stderr.
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(HelpFlags::from_help(&text))
}

impl Instances {
    /// The runtime's arguments for `unit`, and a note for the log.
    pub(super) async fn plan_argv(
        &self,
        unit: &ResidentUnit,
        env: &EffectiveEnv,
    ) -> Result<Vec<OsString>, StartError> {
        let backend = self
            .backends
            .get(&unit.runtime)
            .ok_or_else(|| StartError::Unit(format!("unknown runtime {:?}", unit.runtime)))?;
        let flags = probe_help(backend.executable(), env).await?;
        let key_file = self.main_cfg.key_file.to_string_lossy().into_owned();
        let port = self.main_cfg.port;
        let argv = if flags.native_router {
            let ini = self.router_preset(unit)?;
            router_args(ini.as_deref(), port, &key_file, flags.no_autoload)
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
            let args = resolve_args(p).map_err(|e| StartError::Unit(e.to_string()))?;
            single_model_args(&p.model.to_string_lossy(), id, &args.args, port, &key_file)
        };
        if flags.native_router && !flags.no_autoload {
            self.shared.log(format!(
                ">>> RUNTIME: {} does not list --no-models-autoload: a request can load a model",
                unit.runtime
            ));
        }
        Ok(argv.into_iter().map(Into::into).collect())
    }

    /// The preset file for router mode. A `router_ini` in the config is the operator's own
    /// file until `config migrate` (T4.6) turns it into profiles: it is passed on and never
    /// written. Otherwise the preset is generated from the profiles of this env group into the
    /// state dir (DEC-04). `None`: no profile, so the router starts with no preset.
    fn router_preset(&self, unit: &ResidentUnit) -> Result<Option<String>, StartError> {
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
            // A setting the preset cannot carry is an error that names it, never a silent drop.
            let a = resolve_args(p).map_err(|e| {
                StartError::Unit(format!("profile {id:?} cannot go into the preset: {e}"))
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
