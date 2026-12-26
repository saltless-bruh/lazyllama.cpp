//! What ran before a validation, and how it runs again: the same resident unit with the model
//! the router held (REQ-RT-012/AC1, REQ-RT-020/AC1).
use super::instances::{Instances, ResidentUnit};
use super::pinned::Pinned;
use super::switch::{SwitchError, unless_stopped};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// What ran before, so that it can run again.
pub(super) struct Before {
    pub(super) unit: Option<ResidentUnit>,
    /// What it was started with: the restore runs this file again.
    pinned: Option<Arc<Pinned>>,
    applied: Option<(String, String)>,
    loaded: Option<String>,
}

impl Instances {
    /// `Err`: the model the router holds cannot be read, so a stop would lose it.
    pub(super) async fn before(&self) -> Result<Before, String> {
        let unit = self.current_unit().await;
        let pinned = self
            .ran()
            .filter(|p| unit.as_ref().is_some_and(|u| u.runtime == p.runtime));
        let router = pinned
            .as_ref()
            .is_some_and(|p| p.running.exited().is_none() && p.caps.has("native_router"));
        let applied = self.applied().await;
        let loaded = if router {
            self.loaded_model().await.map_err(|e| {
                format!("the model that the runtime holds cannot be read ({e}); nothing stopped")
            })?
        } else {
            None
        };
        Ok(Before {
            unit,
            pinned,
            applied,
            loaded,
        })
    }

    /// Start what ran before and load what it held. `Ok(None)`: an operator stop came first.
    /// `Ok(Some(warning))`: restored, but the file it runs from has other bytes than before.
    pub(super) async fn restore(
        self: &Arc<Self>,
        before: &Before,
        stop: &watch::Receiver<u64>,
    ) -> Result<Option<Option<String>>, String> {
        let Some(was) = &before.unit else {
            return Ok(Some(None));
        };
        let unit = self
            .unit_for(&was.runtime, was.profile.as_deref())
            .or_else(|_| self.unit_for(&was.runtime, None))
            .map_err(|e| e.to_string())?;
        let executable = before.pinned.as_ref().map(|p| p.executable.as_path());
        let started = self.restart_held(unit, stop, executable).await;
        if started.map_err(|e| e.to_string())?.is_none() {
            return Ok(None);
        }
        let now = self.live(&was.runtime);
        let changed = before
            .pinned
            .as_ref()
            .filter(|p| p.other_bytes(now.as_ref().and_then(|n| n.fingerprint.as_ref())));
        let warning = changed.map(|p| {
            format!(
                "{} no longer has the bytes that ran before the validation",
                p.executable.display()
            )
        });
        let mut stop = stop.clone();
        let work = self.load_back(before, &was.runtime);
        match unless_stopped(&mut stop, work).await {
            Ok(done) => done.map(|()| Some(warning)),
            Err(SwitchError::Stopped) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The model and the applied profile of before, on the process that was just started.
    async fn load_back(&self, before: &Before, runtime: &str) -> Result<(), String> {
        let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        self.wait_up(budget).await?;
        let router = self
            .working_caps(runtime)
            .await
            .map_err(|e| e.to_string())?
            .has("native_router");
        match &before.loaded {
            Some(id) if router => self.load_again(id).await?,
            Some(id) => return Err(format!("the runtime has no router any more for {id:?}")),
            None => {}
        }
        if let Some((id, hash)) = &before.applied
            && (!router || before.loaded.as_ref() == Some(id))
        {
            self.mark_applied(id, hash.clone()).await;
        }
        Ok(())
    }
}
