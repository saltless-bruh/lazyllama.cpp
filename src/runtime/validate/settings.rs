//! The settings that reach a runtime beside the typed params: `extra_args` values, the
//! router's preset globals and the env. All are judged by the rules of the typed params.
use super::super::capability::CapabilitySet;
use super::super::fork_caps::{self, ValueProblem};
use super::super::resolved;
use super::{
    CapabilityError, Problems, SAMPLER_IGNORED, ServeMode, missing, not_listed, off_switch_owner,
};
use crate::config::RuntimeDef;
use crate::model::params;
use std::collections::BTreeMap;

/// Why the `[*]` key `key` is a sampler key, under any spelling or env name of the help.
pub fn sampler_key(key: &str, caps: &CapabilitySet) -> Option<String> {
    let listed = caps.preset_key(key).map(|k| k.listed.as_str());
    (params::is_sampler_key(key) || listed.is_some_and(params::is_sampler_key))
        .then(|| SAMPLER_IGNORED.to_string())
}

/// What `config migrate` reports of the `[*]` key `key`, judged as `check_extra` judges a flag
/// (REQ-RT-008): a key is any spelling or env name that the help's options take. A start
/// refuses only the sampler keys of these (see `check_values`).
pub fn refused_key(key: &str, caps: &CapabilitySet) -> Option<String> {
    let flag = format!("--{key}");
    if let Some(why) = sampler_key(key, caps) {
        return Some(why);
    }
    let allowed = caps.preset_key(key).is_some()
        || params::is_preset_only_flag(&flag)
        || off_switch_owner(&flag).is_some_and(|s| s.capability.is_some_and(|c| caps.has(c)));
    (!allowed).then(|| not_listed(&flag, caps))
}

/// The reason that `value_refused` gives, as text.
pub(super) fn refused_value(caps: &CapabilitySet, key: &str, value: &str) -> Option<String> {
    fork_caps::value_refused(caps, key, value).map(|(capability, why)| match why {
        ValueProblem::NoCapability => missing(capability, caps),
        ValueProblem::NotListed => format!(
            "the runtime's help lists no such value for this option (capability {capability})"
        ),
    })
}

/// The settings that reach the runtime beside the typed params: the values in `extra_args`, the
/// router's preset globals and the `LLAMA_ARG_*` env. All are judged by the rule of the typed
/// params.
pub(super) fn check_values(
    extra_args: &[String],
    process_env: &BTreeMap<String, String>,
    def: Option<&RuntimeDef>,
    caps: &CapabilitySet,
    mode: ServeMode,
    out: &mut Problems,
) {
    for (flag, value) in extra_pairs(extra_args) {
        if let Some(why) = value.and_then(|v| refused_value(caps, flag.trim_start_matches('-'), v))
        {
            out.capability(false, flag, why);
        }
    }
    let globals = def.filter(|_| mode == ServeMode::Router);
    for (key, value) in globals.iter().flat_map(|d| &d.preset_globals) {
        if let Some(why) = sampler_key(key, caps).or_else(|| refused_value(caps, key, value)) {
            out.capability(false, &format!("preset_globals.{key}"), why);
        }
    }
    let mut env = def.map(|d| d.env.clone()).unwrap_or_default();
    env.extend(process_env.clone());
    for (name, value) in &env {
        if let Some(why) = refused_value(caps, name, value) {
            out.capability(false, name, why);
        }
    }
}

/// The settings that a start gets without any profile's params: the runtime's preset globals
/// and env, with `process_env` over that env.
pub fn runtime_settings(
    def: Option<&RuntimeDef>,
    process_env: BTreeMap<String, String>,
    caps: &CapabilitySet,
    mode: ServeMode,
) -> Result<(), CapabilityError> {
    let mut problems = Problems::default();
    check_values(&[], &process_env, def, caps, mode, &mut problems);
    problems.into_error().map_or(Ok(()), Err)
}

/// The flags of `extra_args`, each with its value (`flag value` or `flag=value`). The token
/// after a flag whose name carries a credential is its value even when it starts with a dash, so
/// it is never read as a flag, and a credential's value is never given out (T4.6's
/// `secret_key`).
pub(super) fn extra_pairs(extra: &[String]) -> Vec<(&str, Option<&str>)> {
    let mut out = Vec::new();
    let mut it = extra.iter().peekable();
    while let Some(t) = it.next() {
        if !resolved::is_flag(t) {
            continue;
        }
        let (head, inline) = t
            .split_once('=')
            .map_or((t.as_str(), None), |(h, v)| (h, Some(v)));
        let secret = crate::config::secret_key(head);
        let next = match inline {
            Some(_) => None,
            None => it.next_if(|n| secret || !resolved::is_flag(n)),
        };
        let value = inline.or(next.map(String::as_str));
        out.push((head, value.filter(|_| !secret)));
    }
    out
}
