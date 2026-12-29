//! Runtime channels (REQ-RT-011, -012, -013): which profile a candidate is validated with, the
//! record a validation leaves, and whether a build may be promoted. Nothing here builds,
//! fetches or writes into a runtime directory (INV-12).
use super::backend::StartError;
use super::capability::CapabilitySet;
use super::fingerprint::{Build, Fingerprint, build_identity};
use super::instances::Instances;
use super::resolved::resolve_profile_with;
use super::scratch::Check;
use super::validate::ServeMode;
use crate::config::{ConfigV2, profile_check, secret_key};
use crate::storage::records::{self, NoPass};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Said with every verdict (INV-05).
pub const NOTE: &str = "this proves the protocol, not stability; the benchmark comparison with \
                        the stable build comes in P7";

const REDACTED: &str = "<redacted>";

/// The profile a candidate is validated with, and what its probe found.
#[derive(Debug, Clone)]
pub struct Chosen {
    pub profile: String,
    pub caps: CapabilitySet,
    pub fingerprint: Fingerprint,
}

/// Why no profile can be run on the candidate. Nothing was stopped.
#[derive(Debug, thiserror::Error)]
pub enum ChooseError {
    #[error("unknown runtime {0:?}")]
    UnknownRuntime(String),
    #[error("{0}")]
    Probe(StartError),
    #[error("no served profile has what runtime {runtime:?} needs: {}", reasons.join("; "))]
    Capability {
        runtime: String,
        reasons: Vec<String>,
    },
    #[error("no served profile has a model file to validate {runtime:?} with: {}", reasons.join("; "))]
    Model {
        runtime: String,
        reasons: Vec<String>,
    },
    #[error("no served profile to validate runtime {0:?} with")]
    NoProfile(String),
}

/// The profile IDs in the order they are tried: the resident one, the candidate's own by ID,
/// `daemon.fallback_profile`, then every other one by ID.
fn order(cfg: &ConfigV2, runtime: &str, resident: Option<String>) -> Vec<String> {
    let own = cfg
        .profiles
        .iter()
        .filter(|(_, p)| p.runtime == runtime)
        .map(|(id, _)| id.clone());
    let all = resident
        .into_iter()
        .chain(own)
        .chain(cfg.daemon.fallback_profile.clone())
        .chain(cfg.profiles.keys().cloned());
    let mut seen = std::collections::BTreeSet::new();
    all.filter(|id| seen.insert(id.clone())).collect()
}

/// The first served profile that passes capability validation on `runtime` and has its model.
pub async fn choose(i: &Arc<Instances>, runtime: &str) -> Result<Chosen, ChooseError> {
    let cfg = i.config();
    let def = cfg
        .runtimes
        .get(runtime)
        .ok_or_else(|| ChooseError::UnknownRuntime(runtime.into()))?;
    let facts = i.runtime_facts(runtime).await.map_err(ChooseError::Probe)?;
    let backend = i.backend_of(runtime).map_err(ChooseError::Probe)?;
    let mode = if facts.caps.has("native_router") {
        ServeMode::Router
    } else {
        ServeMode::Single
    };
    // only the order of the candidates depends on this: `before` refuses an unreadable list
    let resident = match i.loaded_model().await {
        Ok(Some(m)) => Some(m),
        Ok(None) | Err(_) => i.current_unit().await.and_then(|u| u.profile),
    };
    let (mut capability, mut model) = (Vec::new(), Vec::new());
    for id in order(&cfg, runtime, resident) {
        let Some(p) = cfg.profiles.get(&id).filter(|p| p.serve) else {
            continue;
        };
        if let Err(e) = backend.validate_profile(p, Some(def), &facts.caps, mode) {
            capability.push(format!("profile {id:?}: {}", e.reasons.join("; ")));
        } else if let Err(e) = profile_check(&p.model, Some(&def.server)) {
            model.push(format!("profile {id:?}: {}", e.reason));
        } else {
            return Ok(Chosen {
                profile: id,
                caps: facts.caps,
                fingerprint: facts.fingerprint,
            });
        }
    }
    let runtime = runtime.to_string();
    Err(match (capability.is_empty(), model.is_empty()) {
        (false, _) => {
            capability.extend(model);
            ChooseError::Capability {
                runtime,
                reasons: capability,
            }
        }
        (true, false) => ChooseError::Model {
            runtime,
            reasons: model,
        },
        (true, true) => ChooseError::NoProfile(runtime),
    })
}

/// A value that was measured, or `null` with the reason (INV-18).
fn measured(value: Option<Value>, reason: &str) -> Value {
    match value {
        Some(v) => json!({ "value": v, "reason": null }),
        None => json!({ "value": null, "reason": reason }),
    }
}

/// The hardware the validation ran on, from what the daemon's telemetry read at start.
pub fn hardware(host: &crate::daemon::server::HostFacts) -> Value {
    let gpu = host.has_nvidia;
    json!({
        "gpu": measured(gpu.then(|| json!(host.gpu_name)), "no NVIDIA GPU was detected"),
        "vram_total_gb": measured(gpu.then(|| json!(host.vram_total_gb)), "no NVIDIA GPU was detected"),
        "driver_version": measured(None, "the telemetry does not read the driver version"),
        "cpu": host.cpu_name,
        "cpu_cores": host.cpu_cores,
        "ram_total_gb": host.ram_total_gb,
    })
}

/// Arguments with the value of every secret-named flag replaced.
/// Is the value of this flag or preset key a credential?
fn secret_flag(flag: &str) -> bool {
    // a `...-tokens` flag is a count (`--image-max-tokens`), and hiding "1024" hides nothing
    secret_key(flag) && !flag.to_ascii_lowercase().ends_with("tokens")
}

/// The arguments as they are stored. The hidden values go to `secrets`, so that no log line
/// or failure text shows one.
fn redact_args(args: &[String], secrets: &mut Vec<String>) -> Vec<String> {
    let mut hide = false;
    args.iter()
        .map(|a| {
            if std::mem::take(&mut hide) && !a.starts_with("--") {
                secrets.push(a.clone());
                return REDACTED.to_string();
            }
            match a.split_once('=') {
                Some((flag, value)) if secret_flag(flag) => {
                    secrets.push(value.to_string());
                    format!("{flag}={REDACTED}")
                }
                _ => {
                    hide = a.starts_with('-') && secret_flag(a);
                    a.clone()
                }
            }
        })
        .collect()
}

/// The resolved profile as it ran on `runtime`, secrets redacted (REQ-PROF-009/AC1). Also
/// gives the secret values, so that log lines can be cleared of them.
pub fn snapshot(
    i: &Instances,
    runtime: &str,
    chosen: &Chosen,
    model_sha256: Option<&str>,
) -> Result<(Value, Vec<String>), super::resolved::ResolveError> {
    let mut cfg = (*i.config()).clone();
    if let Some(p) = cfg.profiles.get_mut(&chosen.profile) {
        p.runtime = runtime.to_string();
    }
    let (r, _) = resolve_profile_with(&cfg, &i.daemon_env, &chosen.profile, Some(&chosen.caps))?;
    let mut secrets = Vec::new();
    let env: serde_json::Map<String, Value> = r
        .env
        .vars()
        .iter()
        .map(|(k, v)| {
            if secret_key(k) {
                secrets.push(v.clone());
                (k.clone(), json!(REDACTED))
            } else {
                (k.clone(), json!(v))
            }
        })
        .collect();
    let preset: Vec<(String, String)> = r
        .preset
        .into_iter()
        .map(|(k, v)| {
            let v = if secret_flag(&k) {
                secrets.push(v);
                REDACTED.into()
            } else {
                v
            };
            (k, v)
        })
        .collect();
    let value = json!({
        "profile": r.profile,
        "runtime": r.runtime,
        "args": redact_args(&r.args, &mut secrets),
        "preset": preset,
        "env": env,
        "model_path": r.model_path,
        "model_sha256": model_sha256,
        "resolved_hash": r.resolved_hash,
    });
    Ok((value, secrets))
}

/// `{runtime, binary_sha256, fingerprint, pass, evidence_ids, at}` with what it ran (INV-14).
#[derive(Debug, Serialize)]
pub struct ValidationRecord {
    /// `records::RECORD_SCHEMA`.
    pub schema: u32,
    pub runtime: String,
    pub binary_sha256: String,
    pub fingerprint: Fingerprint,
    pub pass: bool,
    pub evidence_ids: Vec<&'static str>,
    pub at: String,
    pub failure: Option<String>,
    pub evidence: Vec<Check>,
    pub model: Value,
    pub resolved: Value,
    pub hardware: Value,
}

/// A promotion that the records allow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowed {
    pub build: Build,
    pub record: PathBuf,
    /// The build that the last promotion into the target gave it, when one is noted.
    pub last_promoted: Option<Build>,
    /// Records that could not be read, each with why.
    pub damaged: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum PromoteRefusal {
    #[error("the build of {runtime:?} cannot be identified, so no record can match it: {why}")]
    Unidentified { runtime: String, why: String },
    #[error("the validation records in {} cannot be read: {why}", dir.display())]
    Unreadable { dir: PathBuf, why: String },
    /// `damaged` names the files that could not be read as records.
    #[error("{why}{damaged}")]
    NoPass { why: NoPass, damaged: String },
}

/// May the build of `runtime`, hashed now, be promoted (REQ-RT-013/AC1)?
pub async fn allowed(
    target: &str,
    runtime: &str,
    server: &Path,
    records: &Path,
) -> Result<Allowed, PromoteRefusal> {
    let build = build_identity(server)
        .await
        .map_err(|why| PromoteRefusal::Unidentified {
            runtime: runtime.into(),
            why,
        })?;
    let dir = records.to_path_buf();
    let unreadable = |why: String| PromoteRefusal::Unreadable {
        dir: records.to_path_buf(),
        why,
    };
    let scan = tokio::task::spawn_blocking(move || records::scan(&dir))
        .await
        .map_err(|e| unreadable(e.to_string()))?
        .map_err(|e| unreadable(e.to_string()))?;
    let damaged: Vec<String> = scan
        .damaged
        .iter()
        .map(|d| format!("{}: {}", d.path.display(), d.why))
        .collect();
    let record = records::latest_passing(&scan, runtime, &build).map_err(|why| {
        let damaged = damaged
            .iter()
            .map(|d| format!("; damaged record {d}"))
            .collect();
        PromoteRefusal::NoPass { why, damaged }
    })?;
    Ok(Allowed {
        last_promoted: records::last_promoted(records, target),
        build,
        record,
        damaged,
    })
}

#[cfg(test)]
mod tests {
    use super::{redact_args, secret_flag};

    /// Verifies: REQ-RT-012/AC2
    #[test]
    fn counts_of_tokens_are_not_secrets() {
        let args: Vec<String> = ["--image-max-tokens", "1024", "--image-min-tokens=64"]
            .map(String::from)
            .into();
        let mut secrets = Vec::new();
        assert_eq!(redact_args(&args, &mut secrets), args);
        assert!(secrets.is_empty(), "{secrets:?}");
        for flag in ["--api-key", "--hf-token", "--api-key-file"] {
            let args = vec![flag.to_string(), "v".to_string()];
            assert_eq!(redact_args(&args, &mut secrets)[1], "<redacted>", "{flag}");
        }
        assert!(secret_flag("image-token") && !secret_flag("image-max-tokens"));
    }

    /// Verifies: REQ-RT-012/AC2
    #[test]
    fn values_of_secret_named_flags_are_redacted() {
        let args: Vec<String> = ["--api-key", "abc", "--hf-token=xyz", "--ctx-size", "4"]
            .map(String::from)
            .into();
        let mut secrets = Vec::new();
        let redacted = redact_args(&args, &mut secrets);
        assert_eq!(secrets, ["abc", "xyz"]);
        assert_eq!(
            redacted,
            [
                "--api-key",
                "<redacted>",
                "--hf-token=<redacted>",
                "--ctx-size",
                "4"
            ]
        );
    }
}
