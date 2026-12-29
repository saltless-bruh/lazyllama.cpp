//! The env group of a requested profile (REQ-PROF-011/AC1), looked at and changed while the
//! request holds the ensure lock. Lock order: the ensure lock, then (inside the change) the
//! tree lock, then the main slot. The wait for the active streams holds the ensure lock only.
use tokio::sync::OwnedMutexGuard;

use super::ControlApi;
use crate::error::ApiError;
use crate::runtime::switch::execute_held;
use crate::runtime::switch_target::Prepared;

impl ControlApi {
    /// What has to change before `profile` can be loaded; nothing is changed yet. `Err`: the
    /// request is refused, with the runtime as it was.
    pub(super) async fn group_change(&self, profile: &str) -> Result<Option<Prepared>, ApiError> {
        match &self.instances {
            Some(i) => Ok(i.switch_for_request(profile).await?),
            None => Ok(None),
        }
    }

    /// Whether the runtime has no router and its process holds another model than `profile`.
    /// What such a server lists or answers then says nothing about `profile`.
    pub(super) async fn holds_another_model(&self, profile: &str) -> bool {
        match &self.instances {
            Some(i) => i.single_model().await.is_some_and(|m| m != profile),
            None => false,
        }
    }

    /// Restart the runtime for the request, once no stream of another request is active. The
    /// request has no stream of its own yet. A stop of the operator ends it.
    pub(super) async fn change_group(
        &self,
        prepared: Option<Prepared>,
        lock: OwnedMutexGuard<()>,
    ) -> Result<OwnedMutexGuard<()>, ApiError> {
        let (Some(i), Some(prepared)) = (&self.instances, prepared) else {
            return Ok(lock);
        };
        let _queued = self.in_flight.queue();
        self.log(format!(
            ">>> SWITCH: {} (runtime {}), for a request",
            prepared.change.statement(),
            prepared.target.unit.runtime
        ))
        .await;
        match execute_held(i, &prepared, lock).await {
            Ok(lock) => Ok(lock),
            Err(e) => {
                self.log(format!(">>> SWITCH ERROR: {e}")).await;
                Err(e.into())
            }
        }
    }
}
