//! A model the router holds that the daemon did not load (REQ-RT-022/AC3): someone sent a
//! request around the daemon, or the router restarted a worker. It is logged as an anomaly, the
//! daemon is DEGRADED, and the model is unloaded through the router's unload endpoint for that
//! exact model id. No process is signalled (INV-09).
use super::instances::{Instances, LoadError};
use super::router;
use crate::daemon::state::Input;

impl Instances {
    /// The ids of the READY models in the router.
    async fn router_ready(&self) -> Result<Vec<String>, LoadError> {
        let port = self
            .main_pid()
            .await
            .map(|_| self.main_cfg.port)
            .ok_or(LoadError::NotRunning)?;
        let r = self
            .http
            .get(format!("http://127.0.0.1:{port}/models"))
            .bearer_auth(&self.main_cfg.api_key)
            .send()
            .await
            .map_err(|e| LoadError::Request(e.to_string()))?;
        if !r.status().is_success() {
            return Err(LoadError::Status {
                status: r.status().as_u16(),
                body: r.text().await.unwrap_or_default(),
            });
        }
        let body: serde_json::Value = r
            .json()
            .await
            .map_err(|e| LoadError::Request(e.to_string()))?;
        Ok(router::ready_ids(&body))
    }

    /// The ids of the READY models in the router that the daemon did not load.
    pub async fn foreign_models(&self) -> Result<Vec<String>, LoadError> {
        Ok(self
            .router_ready()
            .await?
            .into_iter()
            .filter(|id| !self.loaded_by_us.contains(id))
            .collect())
    }

    /// One pass on a health tick: reconcile while the daemon is READY (during a load, `ensure`
    /// has already recorded its model, but the state says a load is under way). Returns `true`
    /// when something foreign was found, so the tick keeps the daemon DEGRADED for this round.
    pub(super) async fn reconcile_tick(&self) -> bool {
        // What the runtime holds when it first answers is what its own preset asked it to load
        // (`load-on-startup`): the daemon started it, so those models are not foreign.
        if self
            .baseline_pending
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            match self.router_ready().await {
                Ok(ids) => ids.iter().for_each(|id| self.loaded_by_us.add(id)),
                Err(e) => {
                    self.baseline_pending
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    self.shared
                        .log(format!("runtime: cannot read the models at start: {e}"));
                }
            }
            return false;
        }
        if self.shared.state() != crate::daemon::state::DaemonState::Ready {
            return false;
        }
        match self.reconcile_foreign().await {
            Ok(found) => !found.is_empty(),
            Err(e) => {
                self.shared
                    .log(format!("runtime: reconcile of foreign models failed: {e}"));
                true
            }
        }
    }

    /// Unload every foreign model. Returns the ids that were unloaded; the first model that
    /// cannot be unloaded ends the pass with its error, and the daemon stays DEGRADED.
    pub async fn reconcile_foreign(&self) -> Result<Vec<String>, LoadError> {
        let foreign = self.foreign_models().await?;
        if foreign.is_empty() {
            return Ok(foreign);
        }
        for id in &foreign {
            self.shared.log(format!(
                "runtime: ANOMALY: the router holds {id:?}, which the daemon did not load; unloading it"
            ));
        }
        self.shared.apply(Input::Degrade);
        for id in &foreign {
            self.post("/models/unload", serde_json::json!({ "model": id }))
                .await?;
        }
        Ok(foreign)
    }
}
