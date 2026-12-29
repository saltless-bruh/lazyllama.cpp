//! A profile resolved to what the runtime would get (REQ-PROF-009): args, effective env, model
//! and a hash over all of it. Args come from the parameter registry (`model::params`); nothing
//! here checks capabilities: `validate::profile` (T4.9) does, before anything is started. `resolve_args` writes the registry's primary
//! spelling; `resolve_args_with` writes the spelling the probed `--help` lists (REQ-RT-003).
use super::capability::CapabilitySet;
use super::env::{self, EffectiveEnv};
use super::extra_args;
use super::fingerprint::{Fingerprint, Sourced};
use crate::config::{ConfigV2, Profile};
use crate::model::params::{self, FlagSpec, Kind, OffValue, ParamSpec};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("unknown profile {0:?}")]
    UnknownProfile(String),
    #[error("profile {profile:?} names the unknown runtime {runtime:?}")]
    UnknownRuntime { profile: String, runtime: String },
    #[error("profile param {0:?} is not in the parameter registry")]
    UnknownParam(String),
    #[error(
        "profile param {param:?} needs the {capability:?} capability to pick its flag; the runtime is not probed yet"
    )]
    UnresolvedVariant { param: String, capability: String },
    #[error(
        "profile param {param:?} needs the flag {flag}, which the runtime's help lists only as a removed argument, and no other spelling of it is listed"
    )]
    FlagRemoved { param: String, flag: String },
    #[error("the resolved snapshot of the profile cannot be serialized: {0}")]
    Snapshot(#[from] serde_json::Error),
    #[error(
        "extra_args entry {at} cannot be written to a router preset: a value needs the flag before it"
    )]
    BadExtraArg { at: usize },
    #[error("extra_args flag {flag} {why}")]
    RefusedExtraArg { flag: String, why: &'static str },
    #[error("profile param {param:?} has a value that cannot be written as an argument: {found}")]
    BadValue { param: String, found: String },
}

/// The arguments of a profile.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ResolvedArgs {
    /// Every flag, then `extra_args`: the whole effective command-line tail.
    pub args: Vec<String>,
    /// The model-scope params as preset keys (the flag without its dashes) and values.
    pub preset: Vec<(String, String)>,
}

/// The build of the runtime that a profile resolves against, as the fingerprint record has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeBuild {
    pub commit: Sourced<String>,
    pub server_sha256: Sourced<String>,
}

impl RuntimeBuild {
    /// Of `fingerprint`; with none, both are `null` with the reason (INV-18).
    pub fn of(fingerprint: Option<&Fingerprint>) -> Self {
        let unknown = || Sourced::unknown("the runtime is not probed");
        Self {
            commit: fingerprint.map_or_else(unknown, |f| f.commit.clone()),
            server_sha256: fingerprint.map_or_else(unknown, |f| f.server_sha256.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub profile: String,
    pub runtime: String,
    pub args: Vec<String>,
    pub preset: Vec<(String, String)>,
    pub env: EffectiveEnv,
    pub model_path: PathBuf,
    /// `None` until models are hashed: never a made-up value (INV-18).
    pub model_sha256: Option<String>,
    pub model_sha256_note: Option<String>,
    pub fingerprint: RuntimeBuild,
    pub resolved_hash: String,
}

fn text(param: &str, v: &toml::Value) -> Result<String, ResolveError> {
    match v {
        toml::Value::String(s) => Ok(s.clone()),
        toml::Value::Integer(i) => Ok(i.to_string()),
        toml::Value::Float(f) => Ok(f.to_string()),
        toml::Value::Boolean(b) => Ok(b.to_string()),
        other => Err(ResolveError::BadValue {
            param: param.into(),
            found: other.to_string(),
        }),
    }
}

/// The flag or flags of one param. `Ok(None)` for an env param (it goes to the env).
pub(super) fn render(
    spec: &ParamSpec,
    v: &toml::Value,
    flag: &str,
) -> Result<Vec<(String, Option<String>)>, ResolveError> {
    match (spec.kind, v) {
        (Kind::Bool, toml::Value::Boolean(on)) => {
            // An optimization that is on by default is switched off by its flag: `false` writes
            // it, `true` leaves the runtime's default.
            let off_flag = spec.optimization.and_then(|o| match o.off {
                OffValue::Flag(f) => Some(f),
                OffValue::Unset | OffValue::Value(_) => None,
            });
            Ok(match (off_flag, on) {
                (Some(f), false) => vec![(f.to_string(), None)],
                (Some(_), true) => Vec::new(),
                (None, true) => vec![(flag.to_string(), None)],
                (None, false) => Vec::new(),
            })
        }
        (Kind::List, toml::Value::Array(items)) => items
            .iter()
            .map(|i| Ok((flag.to_string(), Some(text(spec.name, i)?))))
            .collect(),
        _ => Ok(vec![(flag.to_string(), Some(text(spec.name, v)?))]),
    }
}

/// `extra_args` as preset pairs, so a router runs them too: `--flag value` becomes
/// `flag = value`, `--flag=value` the same, a flag with no value `flag = true`.
fn extra_preset(
    extra: &[String],
    caps: Option<&CapabilitySet>,
) -> Result<Vec<(String, String)>, ResolveError> {
    if let Some((flag, why)) = extra_args::refused(extra, caps) {
        let split = extra_args::split(extra, caps);
        let before = split.iter().take_while(|a| a.refused.is_none());
        let at = before.map(|a| a.tokens.len()).sum::<usize>() + 1;
        let flag = match caps {
            Some(c) => extra_args::listed_name(flag, c)
                .map_or_else(|| extra_args::place(at), str::to_string),
            None => extra_args::flag_name(flag).to_string(),
        };
        return Err(ResolveError::RefusedExtraArg { flag, why });
    }
    let mut next = 1; // the place of a flag's first token, counted from 1
    extra_args::split(extra, caps)
        .into_iter()
        .map(|a| {
            let at = next;
            next += a.tokens.len();
            if !extra_args::is_flag(a.flag) {
                // never echoed: it may be a credential
                return Err(ResolveError::BadExtraArg { at });
            }
            let key = a.flag.trim_start_matches('-').to_string();
            Ok((key, a.value.unwrap_or("true").to_string()))
        })
        .collect()
}

/// The spelling of a param's flag that the probed help lists. The primary spelling stays when
/// the help lists it or does not mention it. When the help lists it only as removed, the first
/// live alias is used; an opposite switch (`--mmap` for `--no-mmap`) is never taken for a bool.
pub(super) fn spelling<'a>(
    spec: &'a ParamSpec,
    primary: &'a str,
    caps: Option<&CapabilitySet>,
) -> Result<&'a str, ResolveError> {
    let Some(caps) = caps.filter(|c| c.is_removed(primary)) else {
        return Ok(primary);
    };
    let alias = spec
        .aliases
        .iter()
        .copied()
        .filter(|_| spec.kind != Kind::Bool)
        .find(|a| caps.is_live(a));
    alias.ok_or_else(|| ResolveError::FlagRemoved {
        param: spec.name.into(),
        flag: primary.into(),
    })
}

/// As `resolve_args`, with the flag spellings that the probed `caps` list (REQ-RT-003).
pub fn resolve_args_with(p: &Profile, caps: &CapabilitySet) -> Result<ResolvedArgs, ResolveError> {
    resolve(p, Some(caps))
}

/// Registry params of a profile as arguments, then its `extra_args`.
pub fn resolve_args(p: &Profile) -> Result<ResolvedArgs, ResolveError> {
    resolve(p, None)
}

fn resolve(p: &Profile, caps: Option<&CapabilitySet>) -> Result<ResolvedArgs, ResolveError> {
    let mut out = ResolvedArgs::default();
    for (name, value) in &p.params {
        let spec = params::lookup(name).ok_or_else(|| ResolveError::UnknownParam(name.clone()))?;
        let primary = match spec.flag {
            FlagSpec::Flag(f) => f,
            FlagSpec::Variant(cap) => {
                caps.and_then(|c| params::variant_flag(cap, c))
                    .ok_or_else(|| ResolveError::UnresolvedVariant {
                        param: name.clone(),
                        capability: cap.into(),
                    })?
            }
            FlagSpec::Env(_) => continue, // an env param goes to the env
        };
        let flags = render(spec, value, spelling(spec, primary, caps)?)?;
        for (flag, val) in &flags {
            out.args.push(flag.clone());
            out.args.extend(val.clone());
        }
        if spec.scope == params::Scope::Model {
            // One preset key per flag. A list option (`--override-tensor`) is given once, its
            // items joined by commas, as the runtime's own help describes it: a second pair
            // with the same key would replace the first.
            let key_of = |f: &str| f.trim_start_matches('-').to_string();
            if spec.kind == Kind::List {
                if let Some((flag, _)) = flags.first() {
                    let items: Vec<&str> = flags.iter().filter_map(|(_, v)| v.as_deref()).collect();
                    out.preset.push((key_of(flag), items.join(",")));
                }
            } else {
                for (flag, val) in &flags {
                    out.preset
                        .push((key_of(flag), val.clone().unwrap_or_else(|| "true".into())));
                }
            }
        }
    }
    out.preset.extend(extra_preset(&p.extra_args, caps)?);
    out.args.extend(p.extra_args.iter().cloned());
    Ok(out)
}

/// The profile's env params (`FlagSpec::Env`) as variables.
fn env_params(p: &Profile) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, v) in &p.params {
        if let Some(spec) = params::lookup(name)
            && let FlagSpec::Env(var) = spec.flag
            && let toml::Value::Boolean(true) = v
        {
            out.insert(var.to_string(), "1".to_string());
        }
    }
    out
}

/// The env a profile runs with: the daemon's allowlist, the runtime's `env`, the profile's
/// `process_env` and its env params. The warnings name ambient variables that were dropped.
pub fn effective_env(
    cfg: &ConfigV2,
    daemon_env: &[(String, String)],
    runtime: &str,
    profile: Option<&Profile>,
) -> Result<(EffectiveEnv, Vec<String>), ResolveError> {
    let rt = cfg
        .runtimes
        .get(runtime)
        .ok_or_else(|| ResolveError::UnknownRuntime {
            profile: profile.map_or_else(String::new, |p| p.model.display().to_string()),
            runtime: runtime.into(),
        })?;
    let mut process_env = BTreeMap::new();
    if let Some(p) = profile {
        process_env = env_params(p);
        process_env.extend(p.process_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    Ok(env::build(daemon_env, &rt.env, &process_env))
}

#[derive(Serialize)]
struct Snapshot<'a> {
    runtime: &'a str,
    args: &'a [String],
    preset: &'a [(String, String)],
    env: &'a BTreeMap<String, String>,
    model_path: &'a PathBuf,
    model_sha256: &'a Option<String>,
    /// The values only: where one came from is no part of the build, `null` says unknown.
    commit: &'a Option<String>,
    server_sha256: &'a Option<String>,
}

pub fn resolve_profile(
    cfg: &ConfigV2,
    daemon_env: &[(String, String)],
    id: &str,
) -> Result<(ResolvedProfile, Vec<String>), ResolveError> {
    resolve_profile_with(cfg, daemon_env, id, None, None)
}

/// As `resolve_profile`, with the flag spellings that the probed `caps` list and the build that
/// `fingerprint` names. A switch resolves this way, so a variant param (the MoE cache) has its
/// flag (REQ-RT-003).
pub fn resolve_profile_with(
    cfg: &ConfigV2,
    daemon_env: &[(String, String)],
    id: &str,
    caps: Option<&CapabilitySet>,
    fingerprint: Option<&Fingerprint>,
) -> Result<(ResolvedProfile, Vec<String>), ResolveError> {
    let p = cfg
        .profiles
        .get(id)
        .ok_or_else(|| ResolveError::UnknownProfile(id.into()))?;
    if !cfg.runtimes.contains_key(&p.runtime) {
        return Err(ResolveError::UnknownRuntime {
            profile: id.into(),
            runtime: p.runtime.clone(),
        });
    }
    let (env, warnings) = effective_env(cfg, daemon_env, &p.runtime, Some(p))?;
    let ResolvedArgs { args, preset } = resolve(p, caps)?;
    let model_sha256 = None;
    let build = RuntimeBuild::of(fingerprint);
    let snap = Snapshot {
        runtime: &p.runtime,
        args: &args,
        preset: &preset,
        env: env.vars(),
        model_path: &p.model,
        model_sha256: &model_sha256,
        commit: &build.commit.value,
        server_sha256: &build.server_sha256.value,
    };
    let bytes = serde_json::to_vec(&snap)?;
    let resolved_hash = env::hex(&Sha256::digest(bytes));
    Ok((
        ResolvedProfile {
            profile: id.into(),
            runtime: p.runtime.clone(),
            args,
            preset,
            env,
            model_path: p.model.clone(),
            model_sha256,
            model_sha256_note: Some("not measured: model files are not hashed yet".to_string()),
            fingerprint: build,
            resolved_hash,
        },
        warnings,
    ))
}
