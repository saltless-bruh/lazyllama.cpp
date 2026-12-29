//! Everything a validation prepares before anything is stopped (REQ-RT-012/AC1): hashes,
//! the record's snapshot, the scratch preset and the command line.
use super::backend::Backend;
use super::channels;
use super::fingerprint::{Build, build_identity, hash_file};
use super::instances::Instances;
use super::launch::{router_args, single_model_args};
use super::preset::{self, PresetEntry, PresetFormat};
use super::scratch::Scratch;
use super::smoke::Limits;
use super::validate::ServeMode;
use super::validation_run::{Job, ValidateError};
use crate::config::ConfigV2;
use crate::proxy::auth::Redactor;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

/// Everything that is prepared before anything stops.
pub(super) struct Ready {
    pub(super) scratch: Arc<Scratch>,
    pub(super) build: Build,
    pub(super) model: Value,
    pub(super) resolved: Value,
    pub(super) secrets: Vec<String>,
}

pub(super) fn refuse(e: impl std::fmt::Display) -> ValidateError {
    ValidateError::Refused(e.to_string())
}

type Argv = Box<dyn Fn(u16) -> Vec<OsString> + Send + Sync>;

/// The command line of the candidate with the chosen profile, and the preset it names.
async fn command_line(
    cfg: &ConfigV2,
    job: &Job,
    backend: &dyn Backend,
) -> Result<Argv, ValidateError> {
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
    let def = cfg.runtimes.get(&job.runtime);
    let args = backend
        .validate_profile(p, def, caps, mode)
        .map_err(refuse)?;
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
    let path = preset::write_off_worker(&job.scratch_dir, &job.runtime, "scratch0", &text)
        .await
        .map_err(refuse)?;
    let ini = path.to_string_lossy().into_owned();
    let no_autoload = caps.has("no_autoload");
    let argv = move |port| {
        let a = router_args(Some(&ini), port, &key_file, no_autoload);
        a.into_iter().map(OsString::from).collect()
    };
    Ok(Box::new(argv))
}

/// Hashes and checks: all that can refuse or take long.
pub(super) async fn prepare(i: &Arc<Instances>, job: &Job) -> Result<Ready, ValidateError> {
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
    let redactor = Arc::new(Redactor::new(secrets.clone()));
    let argv = command_line(&cfg, job, backend.as_ref()).await?;
    let t = &cfg.daemon.timeouts;
    let scratch = Scratch {
        redactor,
        backend,
        env,
        argv,
        router: job.chosen.caps.has("native_router"),
        model_id: id.clone(),
        key: job.key.clone(),
        limits: Limits {
            first_byte: Duration::from_millis(t.first_byte_ms),
            idle: Duration::from_millis(t.idle_ms),
            // no existing time-out bounds a whole answer: the time to its first byte and
            // one idle time on top of it
            total: Duration::from_millis(t.first_byte_ms.saturating_add(t.idle_ms)),
            max_body: cfg.daemon.max_body_bytes,
        },
    };
    // the candidate's start is a start like any other (INV-03)
    i.warn_unlisted_env(&job.runtime, &scratch.env, &job.chosen.caps);
    Ok(Ready {
        scratch: Arc::new(scratch),
        build,
        model,
        resolved,
        secrets,
    })
}
