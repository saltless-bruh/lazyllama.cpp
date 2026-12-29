//! Read access to the main instance and its resident unit (REQ-RT-020): which unit runs, its
//! PID and health, and what was last applied to it.
use super::backend::Health;
use super::fingerprint::Fingerprint;
use super::instances::{Instances, ResidentUnit};
use std::time::SystemTime;

impl Instances {
    /// The unit last started (also after it stopped): what a restart runs again.
    pub fn last_unit(&self) -> Option<ResidentUnit> {
        self.last_unit
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(u, _)| u.clone())
    }

    /// The fingerprint of the unit that started last, also after it stopped or crashed. `None`
    /// before the first start, or when the runtime has no definition to fingerprint.
    pub fn last_fingerprint(&self) -> Option<Fingerprint> {
        self.last_unit
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(|(_, f)| f.clone())
    }

    /// The profile and the resolved hash last applied to the running process, if any.
    pub async fn applied(&self) -> Option<(String, String)> {
        let g = self.main.lock().await;
        let m = g.as_ref()?;
        Some((m.unit.profile.clone()?, m.applied.clone()?))
    }

    /// `profile` was found resident, with nothing loaded now.
    pub(super) fn note_found(&self, profile: &str) {
        let resident = &self.shared.resident;
        resident.found(resident.epoch(), profile);
    }

    /// The profile of the running process when its runtime has no router: the process holds
    /// that one model.
    pub(crate) async fn single_model(&self) -> Option<String> {
        let unit = self.current_unit().await?;
        let live = self.live(&unit.runtime)?;
        unit.profile.filter(|_| !live.caps.has("native_router"))
    }

    /// What the router holds is not known any more: nothing counts as applied.
    pub(super) async fn clear_applied(&self) {
        if let Some(m) = self.main.lock().await.as_mut() {
            m.applied = None;
        }
    }

    /// Record that `profile` (with this resolved hash) is what the running process now holds.
    /// The unit changes with it, so a later start of the same thing keeps the process.
    pub async fn mark_applied(&self, profile: &str, resolved_hash: String) {
        let mut g = self.main.lock().await;
        let Some(m) = g.as_mut() else {
            return;
        };
        m.unit.profile = Some(profile.to_string());
        m.applied = Some(resolved_hash);
        let unit = m.unit.clone();
        drop(g);
        if let Some((last, _)) = self
            .last_unit
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
        {
            *last = unit;
        }
    }

    pub async fn current_unit(&self) -> Option<ResidentUnit> {
        self.main.lock().await.as_ref().map(|m| m.unit.clone())
    }

    /// Whether there is a main process that has not ended.
    pub(super) async fn main_runs(&self) -> bool {
        let slot = self.main.lock().await;
        slot.as_ref().is_some_and(|m| m.running.exited().is_none())
    }

    /// `key_gate`, with the recorded PID of the instance: what a load through the router takes.
    pub async fn load_gate(&self) -> crate::proxy::KeyGate {
        self.key_gate().guarded_by(self.main_pid().await)
    }

    pub async fn main_pid(&self) -> Option<u32> {
        self.main.lock().await.as_ref().map(|m| m.running.pid())
    }

    pub async fn started_at(&self) -> Option<SystemTime> {
        self.main
            .lock()
            .await
            .as_ref()
            .map(|m| m.running.started_at())
    }

    /// Health of the main instance; `None` when none runs (REQ-RT-016/AC1).
    pub async fn main_health(&self) -> Option<Health> {
        let (backend, running) = {
            let g = self.main.lock().await;
            let m = g.as_ref()?;
            (self.backend(&m.unit.runtime)?, m.running.clone())
        };
        Some(backend.health(&running).await)
    }

    /// Wait for a runtime that is still starting, before it is asked something with the key:
    /// it is not refused only because it is not healthy yet.
    pub(super) async fn settled(&self) {
        if *self.ready.borrow() == crate::proxy::UpstreamState::Starting {
            let budget = std::time::Duration::from_millis(crate::config::MODEL_LOAD_MS);
            // ignored: what is asked next finds the runtime not `Up` and says so itself
            let _ = self.wait_up(budget).await;
        }
    }

    /// Wait until the main instance answers `/health`, or it is down, or `budget` is over.
    pub async fn wait_up(&self, budget: std::time::Duration) -> Result<(), String> {
        use crate::proxy::UpstreamState;
        let mut rx = self.ready_rx();
        match tokio::time::timeout(budget, rx.wait_for(|s| *s != UpstreamState::Starting)).await {
            Ok(Ok(s)) if *s == UpstreamState::Up => Ok(()),
            Ok(_) => Err("the runtime is not running after the start".to_string()),
            Err(_) => Err(format!(
                "the runtime did not become healthy within {} ms",
                budget.as_millis()
            )),
        }
    }

    /// The profile `id` resolved against `caps` and the build of `fingerprint`, with the env it
    /// would run with.
    pub fn resolve_with(
        &self,
        id: &str,
        caps: &super::capability::CapabilitySet,
        fingerprint: Option<&super::fingerprint::Fingerprint>,
    ) -> Result<super::resolved::ResolvedProfile, super::resolved::ResolveError> {
        let (r, _) = super::resolved::resolve_profile_with(
            &self.config(),
            &self.daemon_env,
            id,
            Some(caps),
            fingerprint,
        )?;
        Ok(r)
    }
}
