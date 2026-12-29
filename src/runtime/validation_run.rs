//! `runtime validate` as a disruptive change (REQ-RT-012, REQ-RT-020/AC1, DEC-03): it holds the
//! ensure lock for its whole time, waits for the streams, stops the main runtime, runs the
//! candidate as a scratch instance and restores what ran before, on every way out. An operator
//! stop ends it and leaves the main runtime stopped.
use super::backend::StopError;
use super::channels::{Chosen, NOTE, ValidationRecord};
use super::fingerprint::{LIB_SOURCE, Sourced, build_identity};
use super::instances::Instances;
use super::scratch::{self, Abort, Check, Interrupted, Ports, Scratch};
use super::validation_prepare::{Ready, prepare, refuse};
use crate::proxy::auth::Redactor;
use crate::storage::records;
use serde::Serialize;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::sync::watch;

/// What the daemon gives a validation.
pub struct Job {
    /// The operator's stops since before the request was accepted.
    pub stop: watch::Receiver<u64>,
    pub runtime: String,
    pub chosen: Chosen,
    pub force: bool,
    pub records: PathBuf,
    /// A directory of this run only, under `$XDG_STATE_HOME/lazyllama/scratch/`: the scratch
    /// preset and key go here, never over the main preset. Removed at the end.
    pub scratch_dir: PathBuf,
    /// The scratch runtime's own API key and the 0600 file that holds it.
    pub key: String,
    pub key_file: PathBuf,
    pub ports: Ports,
    pub hardware: Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ValidateError {
    #[error("{0}")]
    Refused(String),
    /// Nothing was started or the run gave no verdict; `restore` says what failed after it.
    #[error("{why}{}", restore.as_deref().map_or_else(String::new, |r| format!("; and the restore failed: {r}")))]
    NoVerdict {
        why: String,
        restore: Option<String>,
    },
    #[error("the main runtime did not stop, so the candidate was not started: {0}")]
    MainStillRunning(#[from] StopError),
    #[error("the validation record cannot be stored: {0}")]
    Record(std::io::Error),
}

impl From<Interrupted> for ValidateError {
    fn from(e: Interrupted) -> Self {
        ValidateError::NoVerdict {
            why: e.to_string(),
            restore: None,
        }
    }
}

/// What happened to the main runtime afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Restored {
    Restored,
    NotRunning,
    OperatorStop,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub runtime: String,
    pub profile: String,
    pub pass: bool,
    pub binary_sha256: String,
    pub record: PathBuf,
    pub checks: Vec<Check>,
    pub failure: Option<String>,
    pub restored: Restored,
    pub restore_error: Option<String>,
    /// Restored, but from a file that changed during the validation.
    pub restore_warning: Option<String>,
    pub note: &'static str,
}

/// The outcome of the part that runs while the main runtime is down.
struct Window {
    checks: Result<Vec<Check>, Interrupted>,
    restored: Restored,
    restore_error: Option<String>,
    restore_warning: Option<String>,
}

/// The scratch run in a task of its own: a panic in it must not skip the restore.
async fn isolated(
    i: &Arc<Instances>,
    scratch: Arc<Scratch>,
    mut ports: Ports,
    mut abort: Abort,
) -> Result<Vec<Check>, Interrupted> {
    let daemon = i.clone();
    let run =
        tokio::spawn(async move { scratch::run(&daemon, &scratch, &mut ports, &mut abort).await });
    run.await
        .unwrap_or_else(|e| Err(Interrupted::Panicked(e.to_string())))
}

/// A scratch runtime that is still there after its run is stopped once more. What stays blocks
/// every start until it exits (`refuse_beside_scratch`).
async fn end_scratch(i: &Arc<Instances>, scratch: &Scratch) {
    let Some(left) = i.scratch() else {
        return;
    };
    match scratch.backend.stop(&left).await {
        Ok(()) => i.hold_scratch(None),
        Err(e) => i.shared.log(format!(
            ">>> VALIDATE ERROR: the scratch runtime (guard pid {}) still runs: {e}",
            left.pid()
        )),
    }
}

/// Stop the main runtime, run the scratch instance, restore. Holds the tree for all of it.
async fn window(
    i: &Arc<Instances>,
    scratch: Arc<Scratch>,
    ports: Ports,
    mut abort: Abort,
) -> Result<Window, ValidateError> {
    // taken before the wait, so that a stop from here on is seen by the restore
    let stop = abort.stop.clone();
    let _tree = abort.guard(i.tree.clone().lock_owned()).await?;
    i.refuse_beside_scratch().map_err(refuse)?;
    let before = i.before().await.map_err(ValidateError::Refused)?;
    if before.unit.is_some() {
        i.shared
            .log(">>> VALIDATE: the main runtime stops for the validation".into());
        i.stop_held().await?;
    }
    let checks = if stop.has_changed().unwrap_or(true) {
        Err(Interrupted::Stopped)
    } else {
        isolated(i, scratch.clone(), ports, abort).await
    };
    end_scratch(i, &scratch).await;
    let (mut restore_error, mut restore_warning) = (None, None);
    let restored = if before.unit.is_none() {
        Restored::NotRunning
    } else {
        match i.restore(&before, &stop).await {
            Ok(Some(warning)) => {
                restore_warning = warning;
                Restored::Restored
            }
            Ok(None) => Restored::OperatorStop,
            Err(e) => {
                restore_error = Some(e);
                Restored::Failed
            }
        }
    };
    if let Some(e) = &restore_error {
        i.shared
            .log(format!(">>> VALIDATE ERROR: the restore failed: {e}"));
    }
    if let Some(w) = &restore_warning {
        i.shared.log(format!(">>> VALIDATE WARNING: {w}"));
    }
    // a scratch tree that stayed is said, also when nothing had to be restored
    if let Some(left) = i.scratch()
        && restore_error.is_none()
    {
        restore_error = Some(format!(
            "the scratch runtime (guard pid {}) still runs",
            left.pid()
        ));
    }
    Ok(Window {
        checks,
        restored,
        restore_error,
        restore_warning,
    })
}

/// The record of a run that gave a verdict, after the build is hashed again.
async fn conclude(
    i: &Arc<Instances>,
    job: &Job,
    ready: Ready,
    mut checks: Vec<Check>,
) -> Result<(ValidationRecord, PathBuf), ValidateError> {
    let cfg = i.config();
    let server = cfg.runtimes.get(&job.runtime).map(|d| d.server.clone());
    let after = match &server {
        Some(s) => build_identity(s).await,
        None => Err("the runtime is no longer configured".to_string()),
    };
    let unchanged = match after {
        Ok(now) if now == ready.build => Ok("the build is the one that ran".to_string()),
        Ok(_) => Err("the build changed during the validation".to_string()),
        Err(e) => Err(format!("the build cannot be hashed again: {e}")),
    };
    checks.push(Check {
        id: "build_unchanged",
        ok: unchanged.is_ok(),
        detail: unchanged.unwrap_or_else(|e| e),
    });
    let redactor = Redactor::new(ready.secrets);
    for c in &mut checks {
        c.detail = redactor.redact(&c.detail);
    }
    let failure = checks
        .iter()
        .find(|c| !c.ok)
        .map(|c| format!("{}: {}", c.id, c.detail));
    let mut fingerprint = job.chosen.fingerprint.clone();
    fingerprint.server_sha256 = Sourced::found(
        ready.build.server_sha256.clone(),
        "sha256 of the server, hashed for this validation",
    );
    fingerprint.libs = Sourced::found(
        ready.build.libs.clone(),
        format!("{LIB_SOURCE}, hashed for this validation"),
    );
    let mut evidence_ids = vec!["capabilities"];
    evidence_ids.extend(checks.iter().map(|c| c.id));
    let record = ValidationRecord {
        schema: records::RECORD_SCHEMA,
        runtime: job.runtime.clone(),
        binary_sha256: ready.build.server_sha256,
        fingerprint,
        pass: failure.is_none(),
        evidence_ids,
        at: jiff::Timestamp::now().to_string(),
        failure,
        evidence: checks,
        model: ready.model,
        resolved: ready.resolved,
        hardware: job.hardware.clone(),
    };
    let dir = job.records.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let path = records::save(&dir, &record.binary_sha256, &record)?;
        Ok::<_, std::io::Error>((record, path))
    })
    .await
    .map_err(|e| ValidateError::Record(std::io::Error::other(e)))?;
    stored.map_err(ValidateError::Record)
}

/// Validate `job.runtime`. Dropping the sender of `gone` ends the run: before anything stopped
/// nothing changes, afterwards the main runtime is restored and no record is stored.
pub async fn run(
    i: Arc<Instances>,
    job: Job,
    gone: oneshot::Receiver<()>,
) -> Result<Report, ValidateError> {
    let scratch_dir = job.scratch_dir.clone();
    let result = validate_runtime(&i, job, gone).await;
    if let Err(e) = std::fs::remove_dir_all(&scratch_dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        i.shared.log(format!(
            ">>> VALIDATE: cannot remove {}: {e}",
            scratch_dir.display()
        ));
    }
    result
}

async fn validate_runtime(
    i: &Arc<Instances>,
    mut job: Job,
    gone: oneshot::Receiver<()>,
) -> Result<Report, ValidateError> {
    let mut abort = Abort {
        stop: job.stop.clone(),
        gone,
    };
    let ready = abort.guard(prepare(i, &job)).await??;
    let flight = i.in_flight();
    if job.force {
        flight.cancel_all();
    }
    let _ensure = abort.guard(i.ensure_lock().lock_owned()).await?;
    if job.force {
        flight.cancel_all();
    }
    abort.guard(flight.wait_idle()).await?;
    // the port picker is used once; an empty one stands in for it
    let ports = std::mem::replace(
        &mut job.ports,
        Box::new(|| Err(std::io::Error::other("the ports were used"))),
    );
    let w = window(i, ready.scratch.clone(), ports, abort).await?;
    let checks = match w.checks {
        Ok(c) => c,
        Err(e) => {
            return Err(ValidateError::NoVerdict {
                why: e.to_string(),
                restore: w.restore_error,
            });
        }
    };
    let (record, path) =
        conclude(i, &job, ready, checks)
            .await
            .map_err(|e| match &w.restore_error {
                // one message for both: neither failure may hide the other
                Some(r) => ValidateError::NoVerdict {
                    why: e.to_string(),
                    restore: Some(r.clone()),
                },
                None => e,
            })?;
    i.shared.log(format!(
        ">>> VALIDATE: {} {} ({})",
        record.runtime,
        if record.pass { "passed" } else { "failed" },
        path.display()
    ));
    Ok(Report {
        runtime: record.runtime,
        profile: job.chosen.profile,
        pass: record.pass,
        binary_sha256: record.binary_sha256,
        record: path,
        checks: record.evidence,
        failure: record.failure,
        restored: w.restored,
        restore_error: w.restore_error,
        restore_warning: w.restore_warning,
        note: NOTE,
    })
}
