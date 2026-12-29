//! What a client's request for a profile needs from the running runtime (REQ-PROF-011/AC1).
//! A profile of another env group restarts the main instance as a new resident unit, through
//! the switch path of `profile apply`. A profile of another runtime is refused: the operator
//! chose the runtime. A runtime with no router holds one model per process, so there another
//! profile restarts it too.
use super::instances::Instances;
use super::switch::SwitchError;
use super::switch_target::{Prepared, prepare_for_request};
use std::sync::Arc;

impl Instances {
    /// The switch that a request for `id` needs before its load, checked and with nothing
    /// changed; `None`: the running process serves it, or has no preset of ours.
    pub(crate) async fn switch_for_request(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<Option<Prepared>, SwitchError> {
        if self.awaits_request() {
            return self.start_for_request(id).await;
        }
        // with no router the process holds one model: another profile needs another process
        if self.single_model().await.is_some_and(|m| m != id)
            && self.config().profiles.contains_key(id)
        {
            return prepare_for_request(self, id).await.map(Some);
        }
        // with the operator's own preset there are no env groups
        if self.main_cfg.router_ini.is_some() {
            return Ok(None);
        }
        self.refuse_other_runtime(id).await?;
        let cfg = self.config();
        let (Some(p), Some(current)) = (cfg.profiles.get(id), self.current_unit().await) else {
            return Ok(None);
        };
        let unit = self
            .unit_for(&p.runtime, Some(id))
            .map_err(super::switch_target::refuse)?;
        if unit.env_hash == current.env_hash {
            return Ok(None);
        }
        prepare_for_request(self, id).await.map(Some)
    }

    /// A client's request never changes the runtime that the operator chose: `id` of another
    /// runtime than the running one is an error. Judged by the config that is current now.
    pub(super) async fn refuse_other_runtime(&self, id: &str) -> Result<(), SwitchError> {
        let cfg = self.config();
        let (Some(p), Some(current)) = (cfg.profiles.get(id), self.current_unit().await) else {
            return Ok(());
        };
        if p.runtime == current.runtime {
            return Ok(());
        }
        Err(SwitchError::OtherRuntime {
            profile: id.to_string(),
            runtime: p.runtime.clone(),
            active: current.runtime,
        })
    }
}
