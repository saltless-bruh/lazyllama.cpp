//! Profile validation (REQ-RT-008): every typed param and every `extra_args` flag is checked
//! against the probed capabilities and the `--help` flag set before anything is started.
//! A param that needs a capability is valid when the capability is present, whether the probe
//! or an override (`capability_overrides`) says so. A typed param without a capability is
//! refused only when the help lists its flag as removed. Every `extra_args` flag must be listed
//! by the help (a router preset key such as `stop-timeout` is allowed in router mode). Only
//! flag names go into a message, never an argument value.
use super::capability::CapabilitySet;
use super::resolved::{self, ResolveError, ResolvedArgs, resolve_args_with};
use crate::config::Profile;
use crate::model::params::{self, FlagSpec, OffValue, ParamSpec};
use std::collections::BTreeSet;

/// Where the arguments of a profile go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeMode {
    /// Into a section of a router preset.
    Router,
    /// Onto the command line of a single-model server.
    Single,
}

pub const RUNTIME_CAPABILITY_MISSING: &str = "RUNTIME_CAPABILITY_MISSING";

/// The params of a profile that the runtime cannot take, and why. `params[i]` has `reasons[i]`:
/// a typed param by its name, an `extra_args` flag by the flag.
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
}

impl Problems {
    fn into_error(mut self) -> Option<CapabilityError> {
        if self.typed.is_empty() && self.extra.is_empty() {
            return None;
        }
        self.extra.sort();
        self.extra.dedup();
        let (params, reasons) = self.typed.into_iter().chain(self.extra).unzip();
        Some(CapabilityError {
            code: RUNTIME_CAPABILITY_MISSING,
            params,
            reasons,
        })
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
        out.typed.push((
            name.into(),
            "is not in the parameter registry (Appendix D)".into(),
        ));
        return;
    };
    if let Some(cap) = spec.capability {
        if !caps.has(cap) {
            out.typed.push((name.into(), missing(cap, caps)));
        }
        return;
    }
    let FlagSpec::Flag(primary) = spec.flag else {
        return; // an env param, or a variant that `resolve` reports
    };
    // The registry owns the spelling of a typed param, and a help may list only some options:
    // an unlisted flag is not refused. A flag that the help lists only as removed is (it
    // never works), and `spelling` says so unless a live alias takes its place.
    let flags = resolved::spelling(spec, primary, Some(caps))
        .and_then(|f| resolved::render(spec, value, f));
    if let Err(e) = flags {
        out.typed.push((name.into(), resolve_reason(&e)));
    }
}

fn not_listed(flag: &str, caps: &CapabilitySet) -> String {
    if caps.is_removed(flag) {
        format!("{flag} is listed in the runtime's help only as a removed argument")
    } else {
        format!("{flag} is not listed in the runtime's help")
    }
}

/// The text of a resolve error, without the argument value that it may carry.
fn resolve_reason(e: &ResolveError) -> String {
    match e {
        ResolveError::BadExtraArg { .. } => {
            "an extra_args entry is a value with no flag before it".into()
        }
        other => other.to_string(),
    }
}

/// The param whose off switch `flag` is, when it has one.
fn off_switch_owner(flag: &str) -> Option<&'static ParamSpec> {
    params::PARAMS.iter().find(|s| {
        s.optimization
            .is_some_and(|o| matches!(o.off, OffValue::Flag(f) if f == flag))
    })
}

fn check_extra(flag: &str, caps: &CapabilitySet, mode: ServeMode, out: &mut Problems) {
    if mode == ServeMode::Router && params::is_sampler_flag(flag) {
        out.extra.push((
            flag.into(),
            "router presets ignore sampler settings; set it per request".into(),
        ));
        return;
    }
    if off_switch_owner(flag).is_some_and(|s| s.capability.is_some_and(|c| caps.has(c))) {
        return; // the off switch of a feature the runtime has
    }
    if mode == ServeMode::Router && params::is_preset_only_flag(flag) {
        return; // a preset key, not a command-line option: the help cannot list it
    }
    if !caps.is_live(flag) {
        out.extra.push((flag.into(), not_listed(flag, caps)));
    }
}

/// The flag names of `extra_args`, without their values or a `=value`.
fn extra_flags(extra: &[String]) -> BTreeSet<&str> {
    extra
        .iter()
        .filter(|t| resolved::is_flag(t))
        .map(|t| t.split_once('=').map_or(t.as_str(), |(h, _)| h))
        .collect()
}

/// Check `p` against `caps` for `mode` and resolve its arguments. `Err` lists every param the
/// runtime cannot take (REQ-RT-008/AC2): nothing may be started then.
pub fn profile(
    p: &Profile,
    caps: &CapabilitySet,
    mode: ServeMode,
) -> Result<ResolvedArgs, CapabilityError> {
    let mut problems = Problems::default();
    for (name, value) in &p.params {
        check_param(name, value, caps, &mut problems);
    }
    for flag in extra_flags(&p.extra_args) {
        check_extra(flag, caps, mode, &mut problems);
    }
    if let Some(e) = problems.into_error() {
        return Err(e);
    }
    resolve_args_with(p, caps).map_err(|e| CapabilityError {
        code: RUNTIME_CAPABILITY_MISSING,
        params: vec![],
        reasons: vec![resolve_reason(&e)],
    })
}
