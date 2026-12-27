//! The derived baseline of a profile (REQ-PROF-006): a copy with every optimization off, and
//! the names of what this could not switch off. Whether a name turns an optimization on is
//! decided in one place, `turns_on`, from one table, `TURNS_ON`: for the profile's
//! `extra_args` and env, the runtime's env and the router's preset globals.

use super::param_table::{FALSY, PARAMS, Source, TURNS_ON};
use super::params::{FlagSpec, OffValue, ParamSpec, lookup};
use crate::config::{Profile, secret_key};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::resolved::is_flag;
use std::collections::BTreeMap;

/// The source that `name` is: a flag, a preset key or an env name. The help gives the option
/// that another spelling or an env name belongs to.
fn turns_on(name: &str, caps: &CapabilitySet) -> Option<&'static Source> {
    let key = name.trim_start_matches('-');
    let mut spellings = vec![name.to_string(), format!("--{key}"), format!("-{key}")];
    // a negating spelling is listed under the positive one, and turns nothing on by itself
    let listed = caps.preset_key(key).filter(|k| !k.negated);
    spellings.extend(listed.map(|k| format!("--{}", k.listed)));
    TURNS_ON
        .iter()
        .find(|s| s.spellings.iter().any(|f| spellings.iter().any(|n| n == f)))
}

fn is_on(source: &Source, value: Option<&str>) -> bool {
    !value.is_some_and(|v| source.off.contains(&v))
}

/// Does the baseline write this optimization itself? What it writes wins over an env name and
/// over a preset global.
fn writes(baseline: &Profile, spec: &ParamSpec) -> bool {
    match spec.optimization.map(|o| o.off) {
        Some(OffValue::Value(_)) => baseline.params.contains_key(spec.name),
        Some(OffValue::Flag(flag)) => baseline.extra_args.iter().any(|a| a == flag),
        _ => false,
    }
}

/// The optimization that `name` with `value` leaves on in `baseline`.
fn left_on(
    baseline: &Profile,
    caps: &CapabilitySet,
    name: &str,
    value: &str,
) -> Option<&'static ParamSpec> {
    let source = turns_on(name, caps).filter(|s| is_on(s, Some(value)))?;
    let spec = lookup(source.param)?;
    // a feature that is on by default is only there when the runtime has it
    let there = !matches!(spec.optimization.map(|o| o.off), Some(OffValue::Flag(_)))
        || spec.capability.is_some_and(|c| caps.has(c));
    (there && !writes(baseline, spec)).then_some(spec)
}

/// A feature that is on by default has only an off switch. A preset key can deny the switch,
/// which turns the feature on unless the baseline writes it.
fn denies_off_switch(
    baseline: &Profile,
    caps: &CapabilitySet,
    key: &str,
    value: &str,
) -> Option<&'static ParamSpec> {
    PARAMS.iter().find(|spec| {
        let Some(OffValue::Flag(flag)) = spec.optimization.map(|o| o.off) else {
            return false;
        };
        key == flag.trim_start_matches('-')
            && FALSY.contains(&value)
            && spec.capability.is_some_and(|c| caps.has(c))
            && !writes(baseline, spec)
    })
}

/// One flag of `extra_args` with the tokens it holds.
struct Arg<'a> {
    flag: &'a str,
    value: Option<&'a str>,
    tokens: &'a [String],
}

/// `extra_args` flag by flag, as they are read when the args are validated: `flag value` or
/// `flag=value`, and what follows a flag with a credential is its value whatever it looks like.
/// A token that belongs to no flag stands alone.
fn split(extra: &[String]) -> Vec<Arg<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(token) = extra.get(at) {
        let (flag, inline) = match token.split_once('=') {
            Some((head, v)) if is_flag(token) => (head, Some(v)),
            _ => (token.as_str(), None),
        };
        let next = extra
            .get(at + 1)
            .filter(|n| is_flag(token) && inline.is_none() && (secret_key(flag) || !is_flag(n)));
        let len = 1 + usize::from(next.is_some());
        out.push(Arg {
            flag,
            value: inline.or(next.map(String::as_str)),
            tokens: &extra[at..at + len],
        });
        at += len;
    }
    out
}

/// The `extra_args` without what turns an optimization on. A switch with a value after it is
/// kept: taking it out would leave that value with no flag, or lose it.
fn without_optimizations(extra: &[String], caps: &CapabilitySet) -> Vec<String> {
    let dropped = |a: &Arg<'_>| {
        turns_on(a.flag, caps)
            .is_some_and(|s| is_on(s, a.value) && (s.value || a.tokens.len() == 1))
    };
    let kept = split(extra).into_iter().filter(|a| !dropped(a));
    kept.flat_map(|a| a.tokens.to_vec()).collect()
}

/// A copy of the profile with every optimization off (REQ-PROF-006). A feature the runtime has
/// on by default gets its explicit off switch in `extra_args`, when the capability variant says
/// it is on by default. Deriving from a baseline returns the same profile.
pub fn derive_baseline(p: &Profile, caps: &CapabilitySet) -> Profile {
    let mut out = p.clone();
    out.extra_args = without_optimizations(&p.extra_args, caps);
    for spec in PARAMS {
        let Some(opt) = &spec.optimization else {
            continue;
        };
        match opt.off {
            OffValue::Unset => {
                out.params.remove(spec.name);
            }
            OffValue::Value(v) => {
                if let Some(slot) = out.params.get_mut(spec.name) {
                    *slot = toml::Value::String(v.to_string());
                }
            }
            OffValue::Flag(flag) => {
                out.params.remove(spec.name);
                let default_on = opt.default_on_capability_variant.is_some_and(|v| {
                    spec.capability
                        .is_some_and(|cap| caps.variant(cap) == Some(v))
                });
                if default_on && !out.extra_args.iter().any(|a| a == flag) {
                    out.extra_args.push(flag.to_string());
                }
            }
        }
    }
    out.process_env
        .retain(|var, value| !turns_on(var, caps).is_some_and(|s| is_on(s, Some(value))));
    out
}

/// The optimizations that `baseline` (derived from `source`) could not switch off for this
/// runtime, each with why (REQ-PROF-006/AC1, AC2). `runtime_env` is the runtime's own `env`,
/// which a profile cannot take a variable out of; it can set it to another value.
pub fn baseline_gaps(
    baseline: &Profile,
    caps: &CapabilitySet,
    runtime_env: &BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let mut gaps = Vec::new();
    for (var, value) in runtime_env {
        if baseline.process_env.contains_key(var) {
            continue; // the profile's value wins
        }
        if let Some(spec) = left_on(baseline, caps, var, value) {
            let why = format!("the runtime's own env sets {var}; remove it there");
            gaps.push((spec.name, why));
        }
    }
    for arg in split(&baseline.extra_args) {
        let on = turns_on(arg.flag, caps).filter(|s| is_on(s, arg.value));
        if let Some(source) = on {
            let flag = arg.flag;
            let why = format!("extra_args holds {flag}, which cannot be dropped safely");
            gaps.push((source.param, why));
        }
    }
    for spec in PARAMS {
        let Some(opt) = &spec.optimization else {
            continue;
        };
        match opt.off {
            OffValue::Unset => {}
            OffValue::Value(v) => {
                if let FlagSpec::Flag(flag) = spec.flag
                    && baseline.params.contains_key(spec.name)
                    && !caps.is_live(flag)
                {
                    let why = format!("set to {v}, but the runtime's help does not list {flag}");
                    gaps.push((spec.name, why));
                }
            }
            OffValue::Flag(flag) => {
                let Some(cap) = spec.capability.filter(|c| caps.has(c)) else {
                    continue; // the runtime does not have the feature
                };
                match caps.variant(cap) {
                    None => gaps.push((
                        spec.name,
                        format!("not known whether it is on by default, so {flag} is not written"),
                    )),
                    Some(v)
                        if Some(v) == opt.default_on_capability_variant && !caps.is_live(flag) =>
                    {
                        let why = format!("{flag} is written, but the help does not list it");
                        gaps.push((spec.name, why));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    gaps
}

/// The optimizations that the runtime's `preset_globals` turn on for `baseline` (REQ-PROF-006):
/// a global reaches its router preset section unless the section writes that option itself.
/// Only the key is named, never its value.
pub fn preset_global_gaps(
    baseline: &Profile,
    caps: &CapabilitySet,
    preset_globals: &BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let gap = |(key, value): (&String, &String)| {
        let spec = left_on(baseline, caps, key, value)
            .or_else(|| denies_off_switch(baseline, caps, key, value))?;
        let why = format!("the runtime's preset_globals sets {key}; remove it there");
        Some((spec.name, why))
    };
    preset_globals.iter().filter_map(gap).collect()
}
