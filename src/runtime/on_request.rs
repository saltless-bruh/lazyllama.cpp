//! A default runtime with no router serves one profile per process, so the daemon cannot start
//! it on its own (REQ-DMN-012/AC1). It starts with `preload_profile`, else with the first
//! request for one of its served profiles. An operator's start takes `preload_profile`, else
//! the only served profile. An operator's stop ends the wait: no request starts it again.
use super::instances::Instances;
use super::switch::SwitchError;
use super::switch_target::{Prepared, prepare_for_request};
use crate::config::ConfigV2;
use crate::proxy::UpstreamState;
use std::sync::Arc;
use tokio::sync::watch;

/// The profile that an operator's start of `runtime` takes when it names none.
pub(super) fn start_profile(cfg: &ConfigV2, runtime: &str) -> Option<String> {
    let of_runtime = |id: &str| {
        let p = cfg.profiles.get(id);
        p.is_some_and(|p| p.runtime == runtime && p.serve)
    };
    if let Some(id) = cfg.daemon.preload_profile.as_deref()
        && of_runtime(id)
    {
        return Some(id.to_string());
    }
    let mut served = cfg.profiles.keys().filter(|id| of_runtime(id));
    match (served.next(), served.next()) {
        (Some(only), None) => Some(only.clone()),
        _ => None,
    }
}

impl Instances {
    /// Whether the daemon waits for a request before it starts the runtime.
    pub(crate) fn awaits_request(&self) -> bool {
        self.waiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    /// Nothing waits any more: something was started, or the operator stopped the runtime.
    pub(super) fn end_wait(&self) {
        self.waiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }

    /// Wait for the first request instead of starting `runtime` now. Not after a start or a
    /// stop that came since `stop` was taken: the operator has decided then.
    pub(super) async fn await_request(&self, runtime: &str, stop: &watch::Receiver<u64>) {
        let _tree = self.tree.lock().await;
        if self.current_unit().await.is_some() || self.last_unit().is_some() {
            return;
        }
        *self.waiting.lock().unwrap_or_else(|p| p.into_inner()) = Some(runtime.to_string());
        if stop.has_changed().unwrap_or(true) {
            // requests that wait for a start go on, and get their error
            self.end_wait();
            self.ready.send_replace(UpstreamState::Down);
            return;
        }
        // requests that wait for a start go on, and make it
        self.ready.send_replace(UpstreamState::Down);
        self.shared.log(format!(
            ">>> RUNTIME: {runtime} has no router: it starts with the first request for one of \
             its served profiles"
        ));
    }

    /// The start that a request for `id` makes. The request never picks the runtime.
    pub(super) async fn start_for_request(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<Option<Prepared>, SwitchError> {
        let waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let cfg = self.config();
        let (Some(runtime), Some(p)) = (waiting, cfg.profiles.get(id)) else {
            return Ok(None);
        };
        if p.runtime != runtime {
            return Err(SwitchError::OtherRuntime {
                profile: id.to_string(),
                runtime: p.runtime.clone(),
                active: runtime,
            });
        }
        if !p.serve {
            return Err(SwitchError::UnknownProfile(id.to_string()));
        }
        // `prepared` holds the stop signal from before this look: a stop from then on cancels it
        let prepared = prepare_for_request(self, id).await?;
        if !self.awaits_request() {
            return Err(SwitchError::Stopped);
        }
        Ok(Some(prepared))
    }
}
