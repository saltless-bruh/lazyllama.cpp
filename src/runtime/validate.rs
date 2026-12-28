//! Profile validation (REQ-RT-008): every typed param and every `extra_args` flag is checked
//! against the probed capabilities and the `--help` flag set before anything is started.
//! A param that needs a capability is valid when the capability is present, whether the probe
//! or an override (`capability_overrides`) says so; any other typed param needs its flag in the
//! help (CR-16). A flag the help lists only as removed is unsupported. A router preset key such
//! as `stop-timeout`, which the help cannot list, is allowed in router mode. Only flag and
//! param names go into a message, never a value.
use super::capability::CapabilitySet;
use super::fork_caps::{self, ValueProblem};
use super::resolved::{self, ResolveError, ResolvedArgs, resolve_args_with};
use crate::config::{Check, Profile, RuntimeDef, Unavailable};
use crate::model::params::{self, FlagSpec, OffValue, ParamSpec};
use std::collections::{BTreeMap, BTreeSet};

/// Where the arguments of a profile go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeMode {
    /// Into a section of a router preset.
    Router,
    /// Onto the command line of a single-model server.
    Single,
}

pub const RUNTIME_CAPABILITY_MISSING: &str = "RUNTIME_CAPABILITY_MISSING";
/// A value that cannot be written as an argument is a config error, not a missing capability.
pub const CONFIG_INVALID: &str = "CONFIG_INVALID";

/// The params of a profile that the runtime cannot take, and why. `params[i]` names the param
/// (a typed param, or an `extra_args` flag) and `reasons[i]` starts with it. `code` is
/// `RUNTIME_CAPABILITY_MISSING`, or `CONFIG_INVALID` when only values are wrong.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}: {}", .reasons.join("; "))]
pub struct CapabilityError {
    pub code: &'static str,
    pub params: Vec<String>,
    pub reasons: Vec<String>,
}

#[derive(Default)]
struct Problems {
    typed: Vec<(String, String)>,
    extra: Vec<(String, String)>,
    /// Problems that name no param (the profile or its runtime is unknown).
    other: Vec<String>,
    invalid_only: bool,
}

impl Problems {
    fn capability(&mut self, typed: bool, param: &str, why: String) {
        self.invalid_only = false;
        let list = if typed {
            &mut self.typed
        } else {
            &mut self.extra
        };
        list.push((param.into(), why));
    }

    /// A `resolve` failure: a variant or removed flag is a capability problem, the rest is not.
    fn resolve(&mut self, e: &ResolveError) {
        let (param, why, capability) = resolve_problem(e);
        let none_yet = self.typed.is_empty() && self.extra.is_empty() && self.other.is_empty();
        match param {
            Some(p) => self.typed.push((p, why)),
            None => self.other.push(why),
        }
        if capability {
            self.invalid_only = false;
        } else if none_yet {
            self.invalid_only = true;
        }
    }

    fn into_error(mut self) -> Option<CapabilityError> {
        if self.typed.is_empty() && self.extra.is_empty() && self.other.is_empty() {
            return None;
        }
        self.extra.sort();
        self.extra.dedup();
        let (params, mut reasons): (Vec<String>, Vec<String>) = self
            .typed
            .into_iter()
            .chain(self.extra)
            .map(|(p, why)| (p.clone(), format!("{p}: {why}")))
            .unzip();
        reasons.extend(self.other);
        Some(CapabilityError {
            code: if self.invalid_only {
                CONFIG_INVALID
            } else {
                RUNTIME_CAPABILITY_MISSING
            },
            params,
            reasons,
        })
    }
}

/// `(param, reason, is a capability problem)` of a resolve error, with no value in the text.
fn resolve_problem(e: &ResolveError) -> (Option<String>, String, bool) {
    match e {
        ResolveError::UnresolvedVariant { param, capability } => (
            Some(param.clone()),
            format!(
                "needs the {capability} capability's variant to pick its flag, which is not known"
            ),
            true,
        ),
        ResolveError::FlagRemoved { param, flag } => (
            Some(param.clone()),
            format!("{flag} is listed in the runtime's help only as a removed argument"),
            true,
        ),
        ResolveError::UnknownParam(p) => (
            Some(p.clone()),
            "is not in the parameter registry (Appendix D)".into(),
            false,
        ),
        ResolveError::BadValue { param, .. } => (
            Some(param.clone()),
            "has a value that cannot be written as an argument (the value is not shown)".into(),
            false,
        ),
        ResolveError::BadExtraArg { .. } => (
            None,
            "an extra_args entry is a value with no flag before it".into(),
            false,
        ),
        ResolveError::UnknownProfile(_)
        | ResolveError::UnknownRuntime { .. }
        | ResolveError::Snapshot(_) => (None, e.to_string(), false),
    }
}

fn missing(cap: &str, caps: &CapabilitySet) -> String {
    let why = caps
        .get(cap)
        .and_then(|c| c.evidence.as_deref())
        .map_or_else(String::new, |e| format!(" ({e})"));
    format!("needs the {cap} capability, which this runtime does not have{why}")
}

/// A typed param: its capability when it needs one, else every flag it writes.
fn check_param(name: &str, value: &toml::Value, caps: &CapabilitySet, out: &mut Problems) {
    let Some(spec) = params::lookup(name) else {
        out.resolve(&ResolveError::UnknownParam(name.into()));
        return;
    };
    if let FlagSpec::Flag(flag) = spec.flag
        && let Some(text) = value.as_str()
        && let Some(why) = refused_value(caps, flag.trim_start_matches('-'), text)
    {
        out.capability(true, name, why);
        return;
    }
    if let Some(cap) = spec.capability {
        if !caps.has(cap) {
            out.capability(true, name, missing(cap, caps));
        }
        return;
    }
    let FlagSpec::Flag(primary) = spec.flag else {
        return; // an env param, or a variant that `resolve` reports
    };
    // `spelling` refuses a flag that the help lists only as removed, unless a live alias
    // takes its place; the written flag must then be listed (CR-16).
    let flags = resolved::spelling(spec, primary, Some(caps))
        .and_then(|f| resolved::render(spec, value, f));
    match flags {
        Ok(flags) => {
            for (flag, _) in flags.iter().filter(|(f, _)| !caps.is_live(f)) {
                out.capability(true, name, not_listed(flag, caps));
            }
        }
        Err(e) => out.resolve(&e),
    }
}

/// Whether the runtime can take `spec` at all, by the rules of `check_param`. `Ok` is the flag
/// spelling that would be written (`None` for an env param); `Err` is the reason to show.
pub fn param_support(
    spec: &'static ParamSpec,
    caps: &CapabilitySet,
) -> Result<Option<&'static str>, String> {
    if let Some(cap) = spec.capability.filter(|c| !caps.has(c)) {
        return Err(missing(cap, caps));
    }
    let FlagSpec::Flag(primary) = spec.flag else {
        return Ok(None);
    };
    let flag =
        resolved::spelling(spec, primary, Some(caps)).map_err(|_| not_listed(primary, caps))?;
    if spec.capability.is_none() && !caps.is_live(flag) {
        return Err(not_listed(flag, caps));
    }
    Ok(Some(flag))
}

fn not_listed(flag: &str, caps: &CapabilitySet) -> String {
    if caps.is_removed(flag) {
        format!("{flag} is listed in the runtime's help only as a removed argument")
    } else {
        format!("{flag} is not listed in the runtime's help")
    }
}

/// The param whose off switch `flag` is, when it has one.
fn off_switch_owner(flag: &str) -> Option<&'static ParamSpec> {
    params::PARAMS.iter().find(|s| {
        s.optimization
            .is_some_and(|o| matches!(o.off, OffValue::Flag(f) if f == flag))
    })
}

/// Why a sampler flag is refused for a router (REQ-RT-008/AC3).
pub const SAMPLER_IGNORED: &str = "router presets ignore sampler settings; set it per request";

/// The sampler flags of `extra_args`.
pub fn sampler_flags(extra_args: &[String]) -> Vec<&str> {
    extra_pairs(extra_args)
        .into_iter()
        .map(|(flag, _)| flag)
        .filter(|flag| params::is_sampler_flag(flag))
        .collect()
}

fn check_extra(flag: &str, caps: &CapabilitySet, mode: ServeMode, out: &mut Problems) {
    if mode == ServeMode::Router && params::is_sampler_flag(flag) {
        out.capability(false, flag, SAMPLER_IGNORED.to_string());
        return;
    }
    if off_switch_owner(flag).is_some_and(|s| s.capability.is_some_and(|c| caps.has(c))) {
        return; // the off switch of a feature the runtime has
    }
    if mode == ServeMode::Router && params::is_preset_only_flag(flag) {
        return; // a preset key, not a command-line option: the help cannot list it
    }
    if !caps.is_live(flag) {
        out.capability(false, flag, not_listed(flag, caps));
    }
}

/// The reason that `value_refused` gives, as text.
fn refused_value(caps: &CapabilitySet, key: &str, value: &str) -> Option<String> {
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
fn check_values(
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
        if let Some(why) = refused_value(caps, key, value) {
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
fn extra_pairs(extra: &[String]) -> Vec<(&str, Option<&str>)> {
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

/// Check `p` against `caps` for `mode` and resolve its arguments. `Err` lists every param the
/// runtime cannot take (REQ-RT-008/AC2): nothing may be started then.
pub fn profile(
    p: &Profile,
    caps: &CapabilitySet,
    mode: ServeMode,
) -> Result<ResolvedArgs, CapabilityError> {
    profile_on(p, None, caps, mode)
}

/// `profile` on a runtime whose own settings, `def`, reach the process too.
pub fn profile_on(
    p: &Profile,
    def: Option<&RuntimeDef>,
    caps: &CapabilitySet,
    mode: ServeMode,
) -> Result<ResolvedArgs, CapabilityError> {
    let mut problems = Problems::default();
    for (name, value) in &p.params {
        check_param(name, value, caps, &mut problems);
    }
    let flags: BTreeSet<&str> = extra_pairs(&p.extra_args)
        .into_iter()
        .map(|(flag, _)| flag)
        .collect();
    for flag in flags {
        check_extra(flag, caps, mode, &mut problems);
    }
    check_values(
        &p.extra_args,
        &p.process_env,
        def,
        caps,
        mode,
        &mut problems,
    );
    if let Some(e) = problems.into_error() {
        return Err(e);
    }
    resolve_args_with(p, caps).map_err(|e| {
        let mut problems = Problems::default();
        problems.resolve(&e);
        problems.into_error().unwrap_or(CapabilityError {
            code: CONFIG_INVALID,
            params: vec![],
            reasons: vec![],
        })
    })
}

/// The availability of `p` on a probed runtime: `Ok` when `profile` accepts it. The mode is the
/// runtime's own: a router when it has one. One check for the start path and for
/// `/v1/models` and `/v1/status` (REQ-PRX-014/AC2).
pub fn availability(p: &Profile, def: Option<&RuntimeDef>, caps: &CapabilitySet) -> Check {
    let mode = if caps.has("native_router") {
        ServeMode::Router
    } else {
        ServeMode::Single
    };
    profile_on(p, def, caps, mode)
        .map(|_| ())
        .map_err(|e| Unavailable {
            code: e.code,
            reason: e.reasons.join("; "),
        })
}
