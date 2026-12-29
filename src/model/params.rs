//! The parameter registry (REQ-PROF-002/AC1): the one table that maps every typed profile
//! param to its flag or env, type, scope, capability, memory relevance and optimization state.
//! The rows are Appendix D and live in `param_table.rs`; nothing else maps a param to a flag.
//! Fork names (Codacus, Qwen) may appear in this registry's data only (INV-11).

use crate::runtime::capability::CapabilitySet;
use crate::runtime::extra_args::{is_flag, split};

pub use super::baseline::{baseline_gaps, derive_baseline, preset_global_gaps};
pub use super::param_table::{
    INERT, PARAMS, PRESET_ONLY_FLAGS, SAMPLER_FLAGS, Source, TURNS_ON, VARIANT_FLAGS,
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

/// Is `flag` a spelling of a typed param?
pub fn is_registry_flag(flag: &str) -> bool {
    PARAMS
        .iter()
        .any(|s| matches!(s.flag, FlagSpec::Flag(f) if f == flag) || s.aliases.contains(&flag))
}

/// Is `flag` a key that only a router preset section takes (not a command-line option)?
pub fn is_preset_only_flag(flag: &str) -> bool {
    PRESET_ONLY_FLAGS.contains(&flag)
}

/// Is `flag` the off switch of a typed param, such as `--no-mmap`?
pub fn is_switch_flag(flag: &str) -> bool {
    PARAMS.iter().any(|s| {
        s.optimization
            .is_some_and(|o| matches!(o.off, OffValue::Flag(f) if f == flag))
    })
}

/// Is `flag` (as written, without a `=value`) a sampler option?
pub fn is_sampler_flag(flag: &str) -> bool {
    SAMPLER_FLAGS.contains(&flag)
}

/// Is the router preset key `key` a sampler option, under its long or its short spelling?
pub fn is_sampler_key(key: &str) -> bool {
    is_sampler_flag(&format!("--{key}")) || is_sampler_flag(&format!("-{key}"))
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

/// The registry param that the flag of an `extra_args` entry sets, as `(flag, param)`. The off switch of a default-on feature is allowed: it only
/// turns the feature off, and `derive_baseline` writes it.
fn registry_flag(head: &str) -> Option<(&'static str, &'static str)> {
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
    split(args, None)
        .into_iter()
        .filter(|a| is_flag(a.flag))
        .find_map(|a| registry_flag(a.flag))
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
