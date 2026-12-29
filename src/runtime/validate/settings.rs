//! The settings that reach a runtime beside the typed params: `extra_args` values, the
//! router's preset globals and the env. All are judged by the rules of the typed params.
use super::super::capability::CapabilitySet;
use super::super::extra_args::{is_flag, secret, split};
use super::super::fork_caps::{self, ValueProblem};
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

/// Why the `[*]` key `key` may not go into a router preset, judged as `check_extra` judges a
/// flag (REQ-RT-008): a key is any spelling or env name that the help's options take.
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

/// Why `value` may not be given to the option of `key` on this runtime: what
/// `value_refused` says, else what the help's list of values says. `key` is a flag without its
/// dashes (any spelling) or a preset key. The reason never holds the value.
pub(super) fn refused_setting(caps: &CapabilitySet, key: &str, value: &str) -> Option<String> {
    refused_value(caps, key, value).or_else(|| unlisted(caps, key, value))
}

/// The help lists the values of the option, and `value` is none of them (INV-03). Without a
/// list that reads as value names there is no judgement.
fn unlisted(caps: &CapabilitySet, key: &str, value: &str) -> Option<String> {
    let option = caps.preset_key(key).map_or(key, |k| k.listed.as_str());
    let flag = format!("--{option}");
    let listed = caps.choices(&flag)?;
    // `N0,N1` or `FNAME|URL` are placeholders, and `...` says that the list goes on
    let names = listed
        .iter()
        .all(|v| !v.starts_with('.') && !v.bytes().any(|b| b.is_ascii_uppercase()));
    if !names || fork_caps::override_takes(caps, option, value) {
        return None;
    }
    let has = |v: &str| listed.iter().any(|l| l == v);
    // the other words llama.cpp reads as on, off and auto (`common_arg_utils`)
    let on_off = has("on") && has("off");
    let taken = |v: &str| {
        has(v)
            || on_off && ["true", "false", "1", "0", "enabled", "disabled"].contains(&v)
            || on_off && has("auto") && v == "-1"
    };
    let ok = if caps.takes_list(&flag) {
        value.split(',').all(taken)
    } else {
        taken(value)
    };
    (!ok).then(|| {
        format!(
            "the runtime's help lists no such value for this option (listed: {})",
            listed.join(", ")
        )
    })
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
    for (flag, value) in extra_pairs(extra_args, Some(caps)) {
        if let Some(why) =
            value.and_then(|v| refused_setting(caps, flag.trim_start_matches('-'), v))
        {
            out.capability(false, flag, why);
        }
    }
    let globals = def.filter(|_| mode == ServeMode::Router);
    for (key, value) in globals.iter().flat_map(|d| &d.preset_globals) {
        if let Some(why) = refused_key(key, caps).or_else(|| refused_setting(caps, key, value)) {
            out.capability(false, &format!("preset_globals.{key}"), why);
        }
    }
    let mut env = def.map(|d| d.env.clone()).unwrap_or_default();
    env.extend(process_env.clone());
    for (name, value) in &env {
        // llama.cpp reads a `LLAMA_ARG_*` variable as the flag of its option
        let judge = if name.starts_with("LLAMA_ARG_") {
            refused_setting
        } else {
            refused_value
        };
        if let Some(why) = judge(caps, name, value) {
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

/// The flags of `extra_args`, each with its value. A credential's value is never given out
/// (`extra_args::secret`).
pub(super) fn extra_pairs<'a>(
    extra: &'a [String],
    caps: Option<&CapabilitySet>,
) -> Vec<(&'a str, Option<&'a str>)> {
    split(extra, caps)
        .into_iter()
        .filter(|a| is_flag(a.flag))
        .map(|a| (a.flag, a.value.filter(|_| !secret(a.flag, caps))))
        .collect()
}
