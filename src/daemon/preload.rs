//! Startup residency (REQ-DMN-012): load `preload_profile` once the runtime is healthy.
use super::server::{RuntimeModeName, Shared};
use crate::events::Event;
use std::sync::Arc;

/// Load `profile` at startup through the same path as a request (REQ-DMN-012/AC1), once the
/// runtime is healthy, or at once when the load has to start it; status says what happened (AC2).
pub(super) async fn preload(
    api: Arc<crate::proxy::ControlApi>,
    profile: String,
    shared: Arc<Shared>,
) {
    let period = std::time::Duration::from_millis(crate::config::HEALTH_PROBE_MS);
    let end = tokio::time::Instant::now()
        + std::time::Duration::from_millis(crate::config::MODEL_LOAD_MS);
    while shared.mode == RuntimeModeName::Managed
        && shared
            .runtime_health
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_deref()
            != Some("healthy")
        && !api.starts_on_request()
        && tokio::time::Instant::now() < end
    {
        tokio::time::sleep(period).await;
    }
    let req = crate::proxy::EnsureRequest {
        profile: profile.clone(),
        force: None,
    };
    let events = api.events();
    let outcome = api.ensure(req, &crate::proxy::ProgressSink::None).await;
    let failure = match outcome {
        crate::proxy::EnsureOutcome::Loaded { .. } => None,
        crate::proxy::EnsureOutcome::AlreadyResident { .. } => {
            // ignored: send fails only when the hub is gone, so there is no status left to set
            let _ = events.send(Event::ActiveModelSet(profile.clone())).await;
            None
        }
        crate::proxy::EnsureOutcome::Oom(_) => {
            Some("ORACLE_REJECTED: the oracle predicts it does not fit".to_string())
        }
        crate::proxy::EnsureOutcome::Bad(e) | crate::proxy::EnsureOutcome::Err(e) => Some(e),
        crate::proxy::EnsureOutcome::Refused(e) => Some(e.to_string()),
    };
    let result = failure.map_or(Ok(()), Err);
    // ignored: as above
    let _ = events.send(Event::StartupResidency(result)).await;
}

#[cfg(test)]
#[path = "preload_tests.rs"]
mod tests;
