//! Runtime switching and scope-aware apply (REQ-RT-010, REQ-PROF-003, REQ-PROF-011). `plan`
//! says what a change needs; `execute` waits for the main-runtime streams to end (or cancels
//! them with `force`), then restarts the process or reloads only the model. A switch holds the
//! ensure lock for its whole time, so it serializes with model loads (DEC-03).
use super::backend::StartError;
use super::instances::{Instances, LoadError, LoadPath, ResidentUnit};
use super::resolved::ResolvedProfile;
use super::validate::CapabilityError;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;

/// What applying a profile or a runtime needs from the running process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// The process already holds exactly this.
    None,
    /// Same runtime, same env: only model-scope values differ; the process keeps its PID.
    ReloadModel,
    /// Another runtime, another env, or a process-scope value: a new process.
    RestartProcess,
}

impl Change {
    /// The word the CLI and the TUI say before the change is made.
    pub fn statement(self) -> &'static str {
        match self {
            Change::None => "nothing changes: the running process already holds this",
            Change::ReloadModel => "the model will be reloaded; the runtime process keeps running",
            Change::RestartProcess => "the runtime will be restarted as a new process",
        }
    }
}

/// What a change needs, from the running unit and the profile to apply (REQ-PROF-003/AC1).
/// `applied` is the resolved hash last applied to the running process: the same profile with
/// the same hash is `None`. The env is part of the unit, so a process-scope value (an env
/// param, `process_env`) or another runtime is a restart; a model-scope value is a reload.
pub fn plan(current: &ResidentUnit, next: &ResolvedProfile, applied: Option<&str>) -> Change {
    if current.runtime != next.runtime || current.env_hash != next.env.hash() {
        return Change::RestartProcess;
    }
    if current.profile.as_deref() == Some(next.profile.as_str())
        && applied == Some(next.resolved_hash.as_str())
    {
        return Change::None;
    }
    Change::ReloadModel
}

/// What to run, and what to load into it once it runs.
#[derive(Debug, Clone)]
pub struct Target {
    pub unit: ResidentUnit,
    /// Router mode: the model to make resident, with the resolved hash it is recorded under.
    pub load: Option<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum SwitchError {
    #[error("unknown runtime {0:?}")]
    UnknownRuntime(String),
    #[error("unknown profile {0:?}")]
    UnknownProfile(String),
    /// The target cannot run what it is asked: refused before anything was stopped.
    #[error("{0}")]
    Capability(#[from] CapabilityError),
    /// The target cannot be probed or checked: refused before anything was stopped.
    #[error("{0}")]
    Refused(StartError),
    #[error("{0}")]
    Resolve(#[from] super::resolved::ResolveError),
    /// The change failed after the old process ended (or while it was reloading).
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Load(#[from] LoadError),
}

/// What a switch did. A PID that was not measured is `None` (INV-18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SwitchReport {
    pub change: Change,
    pub runtime: String,
    pub profile: Option<String>,
    pub pid_before: Option<u32>,
    pub pid_after: Option<u32>,
    /// Streams that were running when the switch began.
    pub active_at_start: usize,
    /// Streams that `force` cancelled.
    pub cancelled: usize,
}

fn failed(what: &str, e: impl std::fmt::Display) -> SwitchError {
    SwitchError::Failed(format!("{what}: {e}"))
}

/// Carry out `change` for `target`. Takes the ensure lock, plans again against what runs by
/// then (another change may have gone first), waits for `InFlight == 0` with no timeout (the
/// caller may drop this future: nothing has changed until the wait is over), then restarts or
/// reloads in a task that finishes even if the caller is gone. `force` cancels the streams,
/// before the lock too: a change that waits for them holds it.
pub async fn execute(
    i: &Arc<Instances>,
    change: Change,
    target: &Target,
    force: bool,
) -> Result<SwitchReport, SwitchError> {
    let flight = i.in_flight();
    let active_at_start = flight.active();
    let mut cancelled = 0;
    if force && change != Change::None {
        cancelled = flight.cancel_all();
    }
    let lock = i.ensure_lock().lock_owned().await;
    let change = replan(i, change, target).await;
    let pid_before = i.main_pid().await;
    let mut report = SwitchReport {
        change,
        runtime: target.unit.runtime.clone(),
        profile: target.unit.profile.clone(),
        pid_before,
        pid_after: pid_before,
        active_at_start,
        cancelled,
    };
    if change == Change::None {
        return Ok(report);
    }
    if force {
        // streams that started while this change waited for the lock; never counted twice
        report.cancelled = cancelled.max(flight.cancel_all());
    }
    flight.wait_idle().await;
    let (i2, t2) = (i.clone(), target.clone());
    let done = tokio::spawn(async move {
        let _held = lock; // the lock lives as long as the change
        apply(&i2, change, &t2).await
    });
    report.pid_after = done
        .await
        .map_err(|e| failed("the switch task ended early", e))??;
    Ok(report)
}

/// The change as it stands now that the ensure lock is held: `planned` was computed before,
/// and whatever held the lock may have changed the resident unit.
async fn replan(i: &Arc<Instances>, planned: Change, target: &Target) -> Change {
    let Some(now) = i.current_unit().await else {
        return Change::RestartProcess;
    };
    if now.runtime != target.unit.runtime || now.env_hash != target.unit.env_hash {
        return Change::RestartProcess;
    }
    if planned != Change::None {
        return planned;
    }
    match &target.load {
        Some((id, hash)) if i.applied().await != Some((id.clone(), hash.clone())) => {
            Change::ReloadModel
        }
        // without a router the profile is part of the command line
        None if target.unit.profile.is_some() && now.profile != target.unit.profile => {
            Change::RestartProcess
        }
        _ => Change::None,
    }
}

async fn apply(
    i: &Arc<Instances>,
    change: Change,
    target: &Target,
) -> Result<Option<u32>, SwitchError> {
    match change {
        Change::None => Ok(i.main_pid().await),
        Change::RestartProcess => {
            let pid = i
                .restart_main(target.unit.clone())
                .await
                .map_err(|e| failed("the runtime did not start", e))?;
            let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
            i.wait_up(budget).await.map_err(SwitchError::Failed)?;
            load_target(i, target).await?;
            Ok(Some(pid))
        }
        Change::ReloadModel => {
            reload(i, target).await?;
            Ok(i.main_pid().await)
        }
    }
}

/// Make the target model resident through the router's own API and record what was applied.
async fn load_target(i: &Arc<Instances>, target: &Target) -> Result<(), SwitchError> {
    if let Some((id, hash)) = &target.load {
        i.load_model(id, LoadPath::NativeApi).await?;
        i.mark_applied(id, hash.clone()).await;
    }
    Ok(())
}

/// Only the model: write the preset again, unload what the daemon holds, load the target.
async fn reload(i: &Arc<Instances>, target: &Target) -> Result<(), SwitchError> {
    let facts = i
        .runtime_facts(&target.unit.runtime)
        .await
        .map_err(SwitchError::Refused)?;
    i.rewrite_preset(&target.unit, &facts.caps)
        .map_err(|e| failed("cannot write the preset", e))?;
    for id in i.loaded_models().snapshot() {
        i.unload_model(&id, LoadPath::NativeApi).await?;
    }
    load_target(i, target).await
}
