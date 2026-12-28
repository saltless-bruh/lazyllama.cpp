//! What a client's request for a profile needs from the running runtime (REQ-PROF-011/AC1).
//! A profile of another env group restarts the main instance as a new resident unit, through
//! the switch path of `profile apply`. A profile of another runtime is refused: the operator
//! chose the runtime.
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
        // with the operator's own preset there are no env groups
        if self.main_cfg.router_ini.is_some() {
            return Ok(None);
        }
        let cfg = self.config();
        let (Some(p), Some(current)) = (cfg.profiles.get(id), self.current_unit().await) else {
            return Ok(None);
        };
        if p.runtime != current.runtime {
            return Err(SwitchError::OtherRuntime {
                profile: id.to_string(),
                runtime: p.runtime.clone(),
                active: current.runtime,
            });
        }
        let unit = self
            .unit_for(&p.runtime, Some(id))
            .map_err(super::switch_target::refuse)?;
        if unit.env_hash == current.env_hash {
            return Ok(None);
        }
        prepare_for_request(self, id).await.map(Some)
    }
}
