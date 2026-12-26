//! What ran before a validation, and how it runs again: the same resident unit with the model
//! the router held (REQ-RT-012/AC1, REQ-RT-020/AC1).
use super::instances::{Instances, ResidentUnit};
use super::switch::{SwitchError, unless_stopped};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// What ran before, so that it can run again.
pub(super) struct Before {
    pub(super) unit: Option<ResidentUnit>,
    applied: Option<(String, String)>,
    loaded: Option<String>,
}

impl Instances {
    pub(super) async fn before(&self) -> Before {
        let unit = self.current_unit().await;
        let (applied, loaded) = match unit {
            Some(_) => (self.applied().await, self.loaded_model().await),
            None => (None, None),
        };
        Before {
            unit,
            applied,
            loaded,
        }
    }

    /// Start what ran before and load what it held. `Ok(false)`: an operator stop came first.
    pub(super) async fn restore(
        self: &Arc<Self>,
        before: &Before,
        stop: &watch::Receiver<u64>,
    ) -> Result<bool, String> {
        let Some(was) = &before.unit else {
            return Ok(true);
        };
        let unit = self
            .unit_for(&was.runtime, was.profile.as_deref())
            .or_else(|_| self.unit_for(&was.runtime, None))
            .map_err(|e| e.to_string())?;
        let started = self.restart_held(unit, stop).await;
        if started.map_err(|e| e.to_string())?.is_none() {
            return Ok(false);
        }
        let mut stop = stop.clone();
        let work = async {
            let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
            self.wait_up(budget).await?;
            let facts = self
                .runtime_facts(&was.runtime)
                .await
                .map_err(|e| e.to_string())?;
            let router = facts.caps.has("native_router");
            if let Some(id) = before.loaded.as_deref().filter(|_| router) {
                self.load_again(id).await?;
            }
            if let Some((id, hash)) = &before.applied
                && (!router || before.loaded.as_ref() == Some(id))
            {
                self.mark_applied(id, hash.clone()).await;
            }
            Ok::<(), String>(())
        };
        match unless_stopped(&mut stop, work).await {
            Ok(done) => done.map(|()| true),
            Err(SwitchError::Stopped) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
}
