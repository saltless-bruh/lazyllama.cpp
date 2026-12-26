//! `runtime validate` as a disruptive change (REQ-RT-012, REQ-RT-020/AC1, DEC-03): it holds the
//! ensure lock for its whole time, waits for the streams, stops the main runtime, runs the
//! candidate as a scratch instance and restores what ran before, on every way out. An operator
//! stop ends it and leaves the main runtime stopped.
use super::backend::StopError;
use super::channels::{self, Chosen, NOTE, ValidationRecord};
use super::fingerprint::{Build, Sourced, build_identity, hash_file};
use super::instances::Instances;
use super::launch::{router_args, single_model_args};
use super::preset::{self, PresetEntry, PresetFormat};
use super::scratch::{self, Abort, Check, Interrupted, Ports, Scratch};
use super::smoke::Limits;
use super::validate::{self, ServeMode};
use crate::config::ConfigV2;
use crate::proxy::auth::Redactor;
use crate::storage::records;
use serde::Serialize;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

/// What the daemon gives a validation.
pub struct Job {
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
    pub note: &'static str,
}

/// Everything that is prepared before anything stops.
struct Ready {
    scratch: Scratch,
    build: Build,
    model: Value,
    resolved: Value,
    secrets: Vec<String>,
}

fn refuse(e: impl std::fmt::Display) -> ValidateError {
    ValidateError::Refused(e.to_string())
}

type Argv = Box<dyn Fn(u16) -> Vec<OsString> + Send + Sync>;

/// The command line of the candidate with the chosen profile, and the preset it names.
fn command_line(cfg: &ConfigV2, job: &Job) -> Result<Argv, ValidateError> {
    let id = job.chosen.profile.clone();
    let caps = &job.chosen.caps;
    let p = cfg
        .profiles
        .get(&id)
        .ok_or_else(|| refuse(format!("unknown profile {id:?}")))?;
    let key_file = job.key_file.to_string_lossy().into_owned();
    let router = caps.has("native_router");
    let mode = if router {
        ServeMode::Router
    } else {
        ServeMode::Single
    };
    let args = validate::profile(p, caps, mode).map_err(refuse)?;
    if !router {
        let model = p.model.to_string_lossy().into_owned();
        let argv = move |port| {
            let a = single_model_args(&model, &id, &args.args, port, &key_file);
            a.into_iter().map(OsString::from).collect()
        };
        return Ok(Box::new(argv));
    }
    let globals: Vec<(String, String)> = cfg
        .runtimes
        .get(&job.runtime)
        .map(|r| r.preset_globals.clone().into_iter().collect())
        .unwrap_or_default();
    let entry = PresetEntry {
        id: &id,
        model: &p.model,
        args: &args,
    };
    let text = preset::render(PresetFormat::UPSTREAM_ROUTER, &[entry], &globals).map_err(refuse)?;
    let path = preset::write(&job.scratch_dir, &job.runtime, "scratch0", &text).map_err(refuse)?;
    let ini = path.to_string_lossy().into_owned();
    let no_autoload = caps.has("no_autoload");
    let argv = move |port| {
        let a = router_args(Some(&ini), port, &key_file, no_autoload);
        a.into_iter().map(OsString::from).collect()
    };
    Ok(Box::new(argv))
}

/// Hashes and checks: all that can refuse or take long.
async fn prepare(i: &Arc<Instances>, job: &Job) -> Result<Ready, ValidateError> {
    let cfg = i.config();
    let def = cfg
        .runtimes
        .get(&job.runtime)
        .ok_or_else(|| refuse(format!("unknown runtime {:?}", job.runtime)))?;
    let id = &job.chosen.profile;
    let p = cfg
        .profiles
        .get(id)
        .ok_or_else(|| refuse(format!("unknown profile {id:?}")))?;
    let backend = i
        .backend(&job.runtime)
        .ok_or_else(|| refuse("restart the daemon to use this runtime"))?;
    let (env, _) = i.env_of(&cfg, &job.runtime, Some(id)).map_err(refuse)?;
    let build = build_identity(&def.server).await.map_err(refuse)?;
    let (model_sha256, why) = match hash_file(&p.model).await {
        Ok(h) => (Some(h), None),
        Err(e) => (None, Some(e)),
    };
    let model = json!({ "profile": id, "path": p.model, "sha256": model_sha256, "reason": why });
    let (resolved, mut secrets) =
        channels::snapshot(i, &job.runtime, &job.chosen, model_sha256.as_deref())
            .map_err(refuse)?;
    secrets.push(job.key.clone());
    secrets.push(i.main_cfg.api_key.clone());
    let argv = command_line(&cfg, job)?;
    let t = &cfg.daemon.timeouts;
    let scratch = Scratch {
        backend,
        env,
        argv,
        router: job.chosen.caps.has("native_router"),
        model_id: id.clone(),
        key: job.key.clone(),
        limits: Limits {
            first_byte: Duration::from_millis(t.first_byte_ms),
            idle: Duration::from_millis(t.idle_ms),
            max_body: cfg.daemon.max_body_bytes,
        },
    };
    Ok(Ready {
        scratch,
        build,
        model,
        resolved,
        secrets,
    })
}

/// The outcome of the part that runs while the main runtime is down.
struct Window {
    checks: Result<Vec<Check>, Interrupted>,
    restored: Restored,
    restore_error: Option<String>,
}

/// Stop the main runtime, run the scratch instance, restore. Holds the tree for all of it.
async fn window(
    i: &Arc<Instances>,
    scratch: &Scratch,
    ports: &mut Ports,
    abort: &mut Abort,
) -> Result<Window, ValidateError> {
    // taken before the wait, so that a stop from here on is seen by the restore
    let stop = abort.stop.clone();
    let _tree = abort.guard(i.tree.clone().lock_owned()).await?;
    let before = i.before().await;
    if before.unit.is_some() {
        i.shared
            .log(">>> VALIDATE: the main runtime stops for the validation".into());
        i.stop_held().await?;
    }
    let checks = if stop.has_changed().unwrap_or(true) {
        Err(Interrupted::Stopped)
    } else {
        scratch::run(i, scratch, ports, abort).await
    };
    let (restored, restore_error) = if before.unit.is_none() {
        (Restored::NotRunning, None)
    } else if let Err(Interrupted::StillRunning(e)) = &checks {
        (
            Restored::Failed,
            Some(format!("the candidate still runs: {e}")),
        )
    } else {
        match i.restore(&before, &stop).await {
            Ok(true) => (Restored::Restored, None),
            Ok(false) => (Restored::OperatorStop, None),
            Err(e) => (Restored::Failed, Some(e)),
        }
    };
    if let Some(e) = &restore_error {
        i.shared
            .log(format!(">>> VALIDATE ERROR: the restore failed: {e}"));
    }
    Ok(Window {
        checks,
        restored,
        restore_error,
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
        "sha256 of the libllama* and libggml* files, hashed for this validation",
    );
    let mut evidence_ids = vec!["capabilities"];
    evidence_ids.extend(checks.iter().map(|c| c.id));
    let record = ValidationRecord {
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
        stop: i.stop_signal(),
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
    let w = window(i, &ready.scratch, &mut job.ports, &mut abort).await?;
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
        note: NOTE,
    })
}
