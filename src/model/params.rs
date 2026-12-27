//! The parameter registry (REQ-PROF-002/AC1): the one table that maps every typed profile
//! param to its flag or env, type, scope, capability, memory relevance and optimization state.
//! The rows are Appendix D and live in `param_table.rs`; nothing else maps a param to a flag.
//! Fork names (Codacus, Qwen) may appear in this registry's data only (INV-11).

use crate::config::Profile;
use crate::runtime::capability::CapabilitySet;

pub use super::param_table::{
    OTHER_SOURCES, PARAMS, PRESET_ONLY_FLAGS, SAMPLER_FLAGS, VARIANT_FLAGS,
};

/// How a param reaches the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagSpec {
    /// A fixed command-line flag.
    Flag(&'static str),
    /// A flag whose spelling or unit depends on the build; the string is the capability whose
    /// variant decides it (REQ-RT-004/AC2).
    Variant(&'static str),
    /// An environment variable of the runtime process.
    Env(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int {
        min: i64,
        max: i64,
    },
    Float,
    Bool,
    /// A string; the allowed values come from the runtime's help and are checked at apply time.
    Enum,
    Path,
    List,
}

/// What a change of the param needs: a runtime restart or only a model reload (REQ-PROF-003).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Process,
    Model,
}

/// How an optimization is switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffValue {
    /// Remove the param.
    Unset,
    /// Set the param to this explicit value.
    Value(&'static str),
    /// The runtime has the feature on by default and this flag turns it off.
    Flag(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Optimization {
    pub off: OffValue,
    /// The capability variant that records the feature as on by default, if any.
    pub default_on_capability_variant: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: &'static str,
    pub flag: FlagSpec,
    pub kind: Kind,
    pub scope: Scope,
    /// Appendix C capability the runtime must have, if any.
    pub capability: Option<&'static str>,
    pub mem_relevant: bool,
    pub optimization: Option<Optimization>,
    /// Other spellings of the flag: short forms and per-build variants.
    pub aliases: &'static [&'static str],
}

impl ParamSpec {
    pub(super) const fn new(
        name: &'static str,
        flag: FlagSpec,
        kind: Kind,
        scope: Scope,
        mem_relevant: bool,
    ) -> Self {
        Self {
            name,
            flag,
            kind,
            scope,
            capability: None,
            mem_relevant,
            optimization: None,
            aliases: &[],
        }
    }

    pub(super) const fn also(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub(super) const fn needs(mut self, capability: &'static str) -> Self {
        self.capability = Some(capability);
        self
    }

    pub(super) const fn off(mut self, off: OffValue) -> Self {
        self.optimization = Some(Optimization {
            off,
            default_on_capability_variant: None,
        });
        self
    }

    pub(super) const fn off_default_on(mut self, off: OffValue, variant: &'static str) -> Self {
        self.optimization = Some(Optimization {
            off,
            default_on_capability_variant: Some(variant),
        });
        self
    }
}

/// Is `flag` a key that only a router preset section takes (not a command-line option)?
pub fn is_preset_only_flag(flag: &str) -> bool {
    PRESET_ONLY_FLAGS.contains(&flag)
}

/// Is `flag` (as written, without a `=value`) a sampler option?
pub fn is_sampler_flag(flag: &str) -> bool {
    SAMPLER_FLAGS.contains(&flag)
}

/// The flag of a `FlagSpec::Variant` param on this runtime: the spelling of the variant that
/// the probe recorded for `capability`. `None` when the variant is not known.
pub fn variant_flag(capability: &str, caps: &CapabilitySet) -> Option<&'static str> {
    let variant = caps.variant(capability)?;
    let (_, spellings) = VARIANT_FLAGS.iter().find(|(c, _)| *c == capability)?;
    spellings
        .iter()
        .find(|(_, v)| *v == variant)
        .map(|(flag, _)| *flag)
}

pub fn lookup(name: &str) -> Option<&'static ParamSpec> {
    PARAMS.iter().find(|p| p.name == name)
}

/// The registry param whose flag an `extra_args` entry sets, as `(flag, param)`. Matches the
/// `--flag` and `--flag=value` forms. The off switch of a default-on feature is allowed: it only
/// turns the feature off, and `derive_baseline` writes it.
fn registry_flag(arg: &str) -> Option<(&'static str, &'static str)> {
    let head = arg.split_once('=').map_or(arg, |(h, _)| h);
    PARAMS.iter().find_map(|spec| {
        let own = match spec.flag {
            FlagSpec::Flag(f) => Some(f),
            FlagSpec::Variant(_) | FlagSpec::Env(_) => None,
        };
        let off_switch = spec
            .optimization
            .is_some_and(|o| matches!(o.off, OffValue::Flag(f) if f == head));
        if off_switch {
            return None;
        }
        own.into_iter()
            .chain(spec.aliases.iter().copied())
            .find(|f| *f == head)
            .map(|f| (f, spec.name))
    })
}

/// Reject a registry flag in `extra_args` (REQ-PROF-001/AC1): the typed param must be used, so
/// the baseline can turn it off. `Err` is `(flag, param)`.
pub fn check_extra_args(args: &[String]) -> Result<(), (&'static str, &'static str)> {
    args.iter()
        .find_map(|a| registry_flag(a))
        .map_or(Ok(()), Err)
}

/// Check one profile param against the registry. `Err` holds what was expected.
pub fn check(name: &str, value: &toml::Value) -> Result<(), String> {
    let Some(spec) = lookup(name) else {
        return Err("a parameter in the registry (Appendix D)".into());
    };
    let ok = match spec.kind {
        Kind::Int { min, max } => value.as_integer().is_some_and(|n| (min..=max).contains(&n)),
        Kind::Float => value.is_float() || value.is_integer(),
        Kind::Bool => value.is_bool(),
        Kind::Enum | Kind::Path => value.is_str(),
        Kind::List => value
            .as_array()
            .is_some_and(|a| a.iter().all(toml::Value::is_str)),
    };
    if ok {
        return Ok(());
    }
    Err(match spec.kind {
        Kind::Int { min, max } if max == i64::MAX => format!("an integer >= {min}"),
        Kind::Int { min, max } => format!("an integer from {min} to {max}"),
        Kind::Float => "a number".into(),
        Kind::Bool => "a boolean".into(),
        Kind::Enum => "a string".into(),
        Kind::Path => "a path string".into(),
        Kind::List => "an array of strings".into(),
    })
}

/// The optimizations that `baseline` (derived from `source`) could not switch off for this
/// runtime, each with why (REQ-PROF-006/AC1, AC2). `runtime_env` is the runtime's own `env`,
/// which a profile cannot take a variable out of.
pub fn baseline_gaps(
    baseline: &Profile,
    caps: &CapabilitySet,
    runtime_env: &std::collections::BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let mut gaps = Vec::new();
    for (var, value) in runtime_env {
        if let Some(spec) = stays_on(baseline, caps, var, value) {
            let why = format!("the runtime's own env sets {var}; remove it there");
            gaps.push((spec.name, why));
        }
    }
    for spec in PARAMS {
        let Some(opt) = &spec.optimization else {
            continue;
        };
        if let FlagSpec::Env(var) = spec.flag
            && runtime_env.contains_key(var)
        {
            let why = format!("the runtime's own env sets {var}; remove it there");
            gaps.push((spec.name, why));
        }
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
    preset_globals: &std::collections::BTreeMap<String, String>,
) -> Vec<(&'static str, String)> {
    let gap = |key: &str, value: &str| {
        let spec = stays_on(baseline, caps, key, value)
            .or_else(|| switched_on(baseline, caps, key, value))?;
        let why = format!("the runtime's preset_globals sets {key}; remove it there");
        Some((spec.name, why))
    };
    preset_globals
        .iter()
        .filter_map(|(k, v)| gap(k, v))
        .collect()
}

/// The optimization that `name`, an env name or a preset key, leaves on in `baseline` with
/// this value: not the value that switches it off, and not written over by the baseline.
fn stays_on(
    baseline: &Profile,
    caps: &CapabilitySet,
    name: &str,
    value: &str,
) -> Option<&'static ParamSpec> {
    let spec = optimization_of(name, caps)?;
    match spec.optimization.map(|o| o.off) {
        Some(OffValue::Value(off)) if off == value || baseline.params.contains_key(spec.name) => {
            None
        }
        _ => Some(spec),
    }
}

/// A feature that is on by default has only an off switch. A preset key can still turn it on,
/// by the positive spelling or by denying the switch, unless the baseline writes the switch.
fn switched_on(
    baseline: &Profile,
    caps: &CapabilitySet,
    key: &str,
    value: &str,
) -> Option<&'static ParamSpec> {
    let denied = matches!(value, "false" | "0" | "off");
    PARAMS.iter().find(|spec| {
        let Some(OffValue::Flag(flag)) = spec.optimization.map(|o| o.off) else {
            return false;
        };
        let switch = flag.trim_start_matches('-');
        let on = (key == switch && denied) || (switch.strip_prefix("no-") == Some(key) && !denied);
        on && spec.capability.is_some_and(|c| caps.has(c))
            && !baseline.extra_args.iter().any(|a| a == flag)
    })
}

/// The optimization that `name` turns on: an env name or preset key that the help gives for an
/// option, or a flag spelling of the registry without its dashes. The off switch of a
/// default-on feature turns nothing on.
fn optimization_of(name: &str, caps: &CapabilitySet) -> Option<&'static ParamSpec> {
    let mut flags = vec![format!("--{name}"), format!("-{name}")];
    flags.extend(caps.preset_key(name).map(|k| format!("--{}", k.listed)));
    PARAMS.iter().find(|spec| {
        let Some(opt) = &spec.optimization else {
            return false;
        };
        let is = |f: &str| flags.iter().any(|g| g == f);
        let own = match spec.flag {
            FlagSpec::Flag(f) => is(f),
            FlagSpec::Variant(cap) => VARIANT_FLAGS
                .iter()
                .any(|(c, s)| *c == cap && s.iter().any(|(f, _)| is(f))),
            FlagSpec::Env(_) => false,
        };
        let other = OTHER_SOURCES
            .iter()
            .any(|(p, s)| *p == spec.name && s.iter().any(|f| is(f)));
        !matches!(opt.off, OffValue::Flag(_))
            && (own || other || spec.aliases.iter().any(|f| is(f)))
    })
}

/// A copy of the profile with every optimization off (REQ-PROF-006). A feature the runtime has
/// on by default gets its explicit off switch in `extra_args`, when the capability variant says
/// it is on by default. Deriving from a baseline returns the same profile.
pub fn derive_baseline(p: &Profile, caps: &CapabilitySet) -> Profile {
    let mut out = p.clone();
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
        match spec.flag {
            FlagSpec::Env(name) => {
                out.process_env.remove(name);
            }
            FlagSpec::Flag(_) | FlagSpec::Variant(_) => {}
        }
    }
    out.process_env
        .retain(|var, _| optimization_of(var, caps).is_none());
    out
}
