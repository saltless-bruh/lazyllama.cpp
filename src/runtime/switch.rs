//! Runtime switching and scope-aware apply (REQ-RT-010, REQ-PROF-003, REQ-PROF-011). `plan`
//! says what a change needs; `execute` waits for the main-runtime streams to end (or cancels
//! them with `force`), then restarts the process or reloads only the model. A switch holds the
//! ensure lock for its whole time, so it serializes with model loads (DEC-03).
use super::backend::StartError;
use super::instances::{Instances, LoadError, ResidentUnit};
use super::resolved::ResolvedProfile;
use super::switch_target::Prepared;
use super::validate::CapabilityError;
use crate::error::{ApiError, ErrorCode};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedMutexGuard, watch};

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
    /// `router_ini` is the operator's own file: a profile cannot be written into it.
    #[error(
        "the operator's router_ini is in charge of the model settings; remove `router_ini` \
         (run `lazyllama config migrate`) to apply profiles"
    )]
    OperatorPreset,
    /// A client's request never changes the runtime that the operator chose.
    #[error(
        "profile {profile:?} needs runtime {runtime:?} and the active runtime is {active:?}; a \
         request does not change the runtime: run `lazyllama profile apply {profile}`"
    )]
    OtherRuntime {
        profile: String,
        runtime: String,
        active: String,
    },
    #[error("cancelled: the operator stopped the runtime")]
    Stopped,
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

impl From<SwitchError> for ApiError {
    fn from(e: SwitchError) -> ApiError {
        let code = match &e {
            SwitchError::UnknownRuntime(r) => {
                let why = format!("unknown runtime {r:?}");
                return ApiError::new(ErrorCode::RuntimeNotFound, why);
            }
            SwitchError::UnknownProfile(p) => {
                let why = format!("unknown profile {p:?}");
                return ApiError::new(ErrorCode::ModelNotFound, why);
            }
            SwitchError::Capability(c) => {
                let code = if c.code == super::validate::CONFIG_INVALID {
                    ErrorCode::ConfigInvalid
                } else {
                    ErrorCode::RuntimeCapabilityMissing
                };
                return ApiError::new(code, c.reasons.join("; "))
                    .details(json!({ "params": c.params }));
            }
            SwitchError::OtherRuntime { .. } => ErrorCode::ModelNotFound,
            SwitchError::Resolve(_) | SwitchError::OperatorPreset => ErrorCode::ConfigInvalid,
            SwitchError::Stopped
            | SwitchError::Refused(_)
            | SwitchError::Failed(_)
            | SwitchError::Load(_) => ErrorCode::RuntimeStartFailed,
        };
        ApiError::new(code, e.to_string())
    }
}

pub(super) fn failed(what: &str, e: impl std::fmt::Display) -> SwitchError {
    SwitchError::Failed(format!("{what}: {e}"))
}

/// Run `work` unless the operator stops the runtime first.
pub(super) async fn unless_stopped<T>(
    stop: &mut watch::Receiver<u64>,
    work: impl Future<Output = T>,
) -> Result<T, SwitchError> {
    tokio::select! {
        biased;
        _ = stop.changed() => Err(SwitchError::Stopped),
        done = work => Ok(done),
    }
}

/// A switch whose turn has come: the ensure lock is held and the streams have ended.
struct Turn {
    lock: tokio::sync::OwnedMutexGuard<()>,
    now: Prepared,
    report: SwitchReport,
    stop: watch::Receiver<u64>,
}

/// Carry out a prepared switch. Takes the ensure lock and prepares the target again from the
/// current config (another change may have gone first), waits for `InFlight == 0` with no
/// timeout (the caller may drop this future: nothing has changed until the wait is over),
/// prepares once more, then restarts or reloads in a task that finishes even if the caller is
/// gone. A refusal at any of these points leaves the process untouched, and an operator stop
/// cancels the switch. `force` cancels the streams, before the lock too: a change that waits for
/// them holds it.
pub async fn execute(
    i: &Arc<Instances>,
    prepared: &Prepared,
    force: bool,
) -> Result<SwitchReport, SwitchError> {
    execute_then(i, prepared, force, |_| std::future::ready(())).await
}

/// `execute`, then `after` with why the switch failed, if it did. Once the change has begun,
/// `after` runs in the task of the change, so a caller that goes away does not skip it.
pub(crate) async fn execute_then<A, F>(
    i: &Arc<Instances>,
    prepared: &Prepared,
    force: bool,
    after: A,
) -> Result<SwitchReport, SwitchError>
where
    A: FnOnce(Option<String>) -> F + Send + 'static,
    F: Future<Output = ()> + Send,
{
    let turn = match wait_turn(i, prepared, force, None).await {
        Ok(t) => t,
        Err(e) => {
            after(Some(e.to_string())).await;
            return Err(e);
        }
    };
    change(i, turn, after).await.map(|(report, _lock)| report)
}

/// `execute` without `force` for a caller that holds the ensure lock and no stream of its own:
/// the lock comes back once the change is made. A caller that goes away during the change
/// leaves the lock with the change.
pub(crate) async fn execute_held(
    i: &Arc<Instances>,
    prepared: &Prepared,
    lock: OwnedMutexGuard<()>,
) -> Result<OwnedMutexGuard<()>, SwitchError> {
    let turn = wait_turn(i, prepared, false, Some(lock)).await?;
    let done = change(i, turn, |_| std::future::ready(())).await;
    done.map(|(_report, lock)| lock)
}

/// Make the change of `turn`, in a task that holds the lock as long as the change takes.
async fn change<A, F>(
    i: &Arc<Instances>,
    turn: Turn,
    after: A,
) -> Result<(SwitchReport, OwnedMutexGuard<()>), SwitchError>
where
    A: FnOnce(Option<String>) -> F + Send + 'static,
    F: Future<Output = ()> + Send,
{
    let Turn {
        lock,
        now,
        mut report,
        stop,
    } = turn;
    if now.change == Change::None {
        if let Some((id, _)) = &now.target.load {
            // the router holds it (`prepare_profile` asked)
            i.note_found(id);
        }
        after(None).await;
        return Ok((report, lock));
    }
    let i2 = i.clone();
    let done = tokio::spawn(async move {
        let done = {
            let _change = i2.shared.changes.begin();
            let i3 = i2.clone();
            let work = async move { apply(&i3, now.change, &now.target, stop).await };
            run_then(work, after).await
        };
        (lock, done)
    });
    let (lock, done) = done
        .await
        .map_err(|e| failed("the switch task ended early", e))?;
    report.pid_after = done?;
    Ok((report, lock))
}

/// Run `work`, then `after` with why it failed, if it did. A panic in `work` is a failure like
/// any other: it runs in a task of its own, so `after` still runs.
async fn run_then<T, A, F>(
    work: impl Future<Output = Result<T, SwitchError>> + Send + 'static,
    after: A,
) -> Result<T, SwitchError>
where
    T: Send + 'static,
    A: FnOnce(Option<String>) -> F,
    F: Future<Output = ()>,
{
    let done = tokio::spawn(work)
        .await
        .unwrap_or_else(|e| Err(failed("the switch task ended early", e)));
    after(done.as_ref().err().map(ToString::to_string)).await;
    done
}

/// The part of a switch that changes nothing: the caller may drop it.
async fn wait_turn(
    i: &Arc<Instances>,
    prepared: &Prepared,
    force: bool,
    held: Option<OwnedMutexGuard<()>>,
) -> Result<Turn, SwitchError> {
    let mut stop = prepared.stop.clone();
    let flight = i.in_flight();
    let active_at_start = flight.active();
    let mut cancelled = 0;
    if force && prepared.change != Change::None {
        cancelled = flight.cancel_all();
    }
    let lock = match held {
        Some(lock) => lock,
        None => unless_stopped(&mut stop, i.ensure_lock().lock_owned()).await?,
    };
    let mut now = prepared.again(i).await?;
    if now.change != Change::None {
        if force {
            // streams that started while this change waited for the lock; never counted twice
            cancelled = cancelled.max(flight.cancel_all());
        }
        unless_stopped(&mut stop, flight.wait_idle()).await?;
        now = prepared.again(i).await?;
    }
    let pid_before = i.main_pid().await;
    let report = SwitchReport {
        change: now.change,
        runtime: now.target.unit.runtime.clone(),
        profile: now.target.unit.profile.clone(),
        pid_before,
        pid_after: pid_before,
        active_at_start,
        cancelled,
    };
    Ok(Turn {
        lock,
        now,
        report,
        stop,
    })
}

async fn apply(
    i: &Arc<Instances>,
    change: Change,
    target: &Target,
    mut stop: watch::Receiver<u64>,
) -> Result<Option<u32>, SwitchError> {
    match change {
        Change::None => Ok(i.main_pid().await),
        Change::RestartProcess => {
            let pid = i
                .restart_unless(target.unit.clone(), &stop)
                .await
                .map_err(|e| failed("the runtime did not start", e))?
                .ok_or(SwitchError::Stopped)?;
            let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
            unless_stopped(&mut stop, i.wait_up(budget))
                .await?
                .map_err(SwitchError::Failed)?;
            unless_stopped(&mut stop, i.load_target(target)).await??;
            Ok(Some(pid))
        }
        Change::ReloadModel => {
            unless_stopped(&mut stop, reload(i, target)).await??;
            Ok(i.main_pid().await)
        }
    }
}

/// Only the model: the router reads the new preset, then the target is loaded.
async fn reload(i: &Arc<Instances>, target: &Target) -> Result<(), SwitchError> {
    i.settled().await;
    if let Some((id, _)) = &target.load {
        i.reread_preset(&target.unit, id).await?;
    }
    i.load_target(target).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::{SwitchError, run_then};

    /// A change that panics is still reported to `after`, which writes the SWITCH ERROR line.
    #[tokio::test]
    async fn a_change_that_panics_is_reported() {
        let (said, hear) = tokio::sync::oneshot::channel();
        let after = |why: Option<String>| async move {
            let _ = said.send(why);
        };
        let work = async { panic!("boom") as Result<(), SwitchError> };
        let done = run_then(work, after).await;
        assert!(done.is_err());
        let why = hear.await.unwrap().expect("a reason");
        assert!(why.contains("ended early"), "{why}");
    }
}
