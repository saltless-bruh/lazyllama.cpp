//! What a changed profile needs from the running runtime (REQ-TUI-004/AC3). The resident
//! profile goes through the switch (`switch_target`, `switch`). For any other profile no
//! running model changes; a running router is made to read the new preset, because it reads
//! the file only at its start and on request, and would else load the old values.
use super::capability::CapabilitySet;
use super::instances::Instances;
use super::preset;
use super::preset_listing::section_of;
use super::resolved::resolve_profile_with;
use super::router::{UnitState, parse_models};
use super::switch::{Change, SwitchError, failed, plan};
use super::switch_target::{caps_for, new_build, refuse};
use crate::config::ConfigV2;
use std::sync::Arc;
use std::time::Duration;

const LISTING: Duration = Duration::from_millis(1500);

/// How a profile that is not resident gets its new values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextLoad {
    /// The next start of the runtime, or the next switch, writes the preset or command line.
    AtStart,
    /// The running router has read the new preset.
    Reread,
    /// The model is resident now after all: the switch has to make the change.
    Resident,
}

impl Instances {
    /// The capabilities that profile `id` on `runtime` is validated against.
    pub async fn profile_caps(
        self: &Arc<Self>,
        runtime: &str,
        id: &str,
    ) -> Result<CapabilitySet, SwitchError> {
        caps_for(self, runtime, id).await
    }

    /// The preflight of `profile apply` on `next`, the config as it would be: every profile
    /// of the env group of `id`, so that a change is not written when the start would fail.
    pub fn preflight_change(
        &self,
        next: &ConfigV2,
        id: &str,
        caps: &CapabilitySet,
    ) -> Result<(), SwitchError> {
        let p = next
            .profiles
            .get(id)
            .ok_or_else(|| SwitchError::UnknownProfile(id.to_string()))?;
        let unit = self.unit_in(next, &p.runtime, Some(id)).map_err(refuse)?;
        self.preflight_with(next, &unit, caps).map_err(refuse)
    }

    /// The ids the running router has loaded or is loading.
    async fn held_by_router(&self) -> Result<Vec<String>, String> {
        let listing = self.listing("", LISTING).await?;
        Ok(parse_models(&listing)
            .into_iter()
            .filter(|m| !matches!(m.state, Ok(UnitState::Unloaded | UnitState::Failed)))
            .map(|m| m.id)
            .collect())
    }

    /// Does the running runtime hold the model of profile `id` now?
    pub async fn holds(&self, id: &str) -> Result<bool, String> {
        if self.main_pid().await.is_none() {
            return Ok(false);
        }
        let Some(current) = self.current_unit().await else {
            return Ok(false);
        };
        let caps = self
            .working_caps(&current.runtime)
            .await
            .map_err(|e| e.to_string())?;
        if !caps.has("native_router") {
            return Ok(current.profile.as_deref() == Some(id));
        }
        self.settled().await;
        Ok(self.held_by_router().await?.iter().any(|m| m == id))
    }

    /// What applying `id` of `next` (the config as it would be) does to the resident process.
    pub async fn change_for(
        &self,
        next: &ConfigV2,
        id: &str,
        caps: &CapabilitySet,
    ) -> Result<Change, SwitchError> {
        let Some(current) = self.current_unit().await else {
            return Ok(Change::RestartProcess);
        };
        // the hash that is compared was made with the build of the process that holds the model
        let build = self.ran_build(&current.runtime);
        let (resolved, _) =
            resolve_profile_with(next, &self.daemon_env, id, Some(caps), build.as_ref())?;
        let applied = self.applied().await;
        let hash = applied
            .as_ref()
            .filter(|(profile, _)| profile == id)
            .map(|(_, h)| h.as_str());
        let mut change = plan(&current, &resolved, hash);
        // said as `profile apply` will do it
        if new_build(self, &current.runtime, hash, change)
            .await
            .is_some()
        {
            change = Change::RestartProcess;
        }
        Ok(match change {
            Change::ReloadModel if !caps.has("native_router") => Change::RestartProcess,
            change => change,
        })
    }

    /// Whether a change of the resident profile `id` restarts the runtime for a rebuild, as
    /// `change_for` will say of a changed value.
    pub async fn rebuild_restarts(&self, id: &str) -> bool {
        let Some(current) = self.current_unit().await else {
            return false;
        };
        let applied = self.applied().await;
        let hash = applied
            .as_ref()
            .filter(|(profile, _)| profile == id)
            .map(|(_, h)| h.as_str());
        new_build(self, &current.runtime, hash, Change::ReloadModel)
            .await
            .is_some()
    }

    /// Give a running router the new values of `id`, which it does not hold. Nothing that is
    /// loaded may change: when the reread would unload a model (its own settings were changed
    /// in the config too), it is refused.
    pub async fn refresh_preset(self: &Arc<Self>, id: &str) -> Result<NextLoad, SwitchError> {
        let _loads = self.ensure_lock().lock_owned().await;
        let (Some(_), Some(current)) = (self.main_pid().await, self.current_unit().await) else {
            return Ok(NextLoad::AtStart);
        };
        let cfg = self.config();
        let p = cfg
            .profiles
            .get(id)
            .ok_or_else(|| SwitchError::UnknownProfile(id.to_string()))?;
        let unit = self.unit_for(&p.runtime, Some(id)).map_err(refuse)?;
        if unit.runtime != current.runtime || unit.env_hash != current.env_hash {
            return Ok(NextLoad::AtStart);
        }
        let caps = self
            .working_caps(&current.runtime)
            .await
            .map_err(SwitchError::Refused)?;
        if !caps.has("native_router") {
            return Ok(NextLoad::AtStart);
        }
        if self.main_cfg.router_ini.is_some() {
            return Err(SwitchError::OperatorPreset);
        }
        let held = self
            .held_by_router()
            .await
            .map_err(|e| failed("cannot list the models", e))?;
        if held.iter().any(|m| m == id) {
            return Ok(NextLoad::Resident);
        }
        let hex = super::env::hex(&current.env_hash);
        let file = preset::preset_path(&self.main_cfg.state_dir, &current.runtime, &hex)
            .map_err(|e| failed("cannot name the preset", e))?;
        let before = std::fs::read_to_string(&file).unwrap_or_default();
        let after = self
            .preset_text(&cfg, &current, &caps)
            .map_err(SwitchError::Refused)?
            .unwrap_or_default();
        if let Some(m) = held
            .iter()
            .find(|m| section_of(&caps, &before, m) != section_of(&caps, &after, m))
        {
            return Err(failed(
                "the router was not asked to read the preset again",
                format!("that would unload {m}, whose settings changed too: apply {m} first"),
            ));
        }
        self.reread_preset(&current, id).await?;
        Ok(NextLoad::Reread)
    }
}
