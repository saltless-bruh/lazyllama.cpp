//! The tuner's controls for one profile as a runtime can take them (REQ-TUI-004): value,
//! support, choices, scope and notes. All of it is decided here from the probed capabilities;
//! a client only draws it.
use super::capability::CapabilitySet;
use super::validate;
use crate::config::v2::Profile;
use crate::model::controls::{CONTROLS, Control};
use crate::model::params::{self, FlagSpec, Kind, OffValue, ParamSpec, Scope};
use crate::model::views::{ControlView, ValueKind};

/// The effect of a change to a param of `scope` on this runtime: with no router, a model
/// cannot be reloaded on its own, so every change restarts the process (REQ-PROF-003/AC2).
pub fn effective_scope(scope: Scope, caps: &CapabilitySet) -> Scope {
    if caps.has("native_router") {
        scope
    } else {
        Scope::Process
    }
}

/// The name of a scope on the admin API.
pub fn scope_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Model => "model_reload",
        Scope::Process => "runtime_restart",
    }
}

/// `false` of this param writes no flag: it is the same as not setting it.
pub fn false_writes_nothing(spec: &ParamSpec) -> bool {
    spec.kind == Kind::Bool
        && matches!(spec.flag, FlagSpec::Flag(_))
        && !matches!(spec.optimization.map(|o| o.off), Some(OffValue::Flag(_)))
}

/// For a switch that the runtime may have on by default and the tuner cannot turn off.
fn note(spec: &ParamSpec, caps: &CapabilitySet) -> Option<String> {
    let off = spec
        .aliases
        .iter()
        .find(|a| a.starts_with("--no-"))
        .filter(|_| false_writes_nothing(spec))?;
    Some(if caps.is_live(off) {
        format!("default can mean on; no off switch here ({off} goes in extra_args)")
    } else {
        "default can mean on; this build has no off switch".to_string()
    })
}

/// The values a control offers, or why it offers none.
fn choices(
    kind: Kind,
    flag: Option<&str>,
    caps: &CapabilitySet,
    models: &[String],
) -> Result<Vec<String>, String> {
    match kind {
        Kind::Enum => flag
            .and_then(|f| caps.choices(f))
            .map(<[String]>::to_vec)
            .ok_or_else(|| {
                format!(
                    "the runtime's help lists no values for {}",
                    flag.unwrap_or("this setting")
                )
            }),
        Kind::Path if models.is_empty() => Err("no model file is known".into()),
        Kind::Path => Ok(models.to_vec()),
        Kind::List => Err("a list: edit in the config file".into()),
        Kind::Int { .. } | Kind::Float | Kind::Bool => Ok(Vec::new()),
    }
}

fn control_view(
    c: &Control,
    p: &Profile,
    caps: &Result<CapabilitySet, String>,
    models: &[String],
) -> Option<ControlView> {
    let spec = params::lookup(c.param)?;
    let offered = caps.as_ref().map_err(Clone::clone).and_then(|caps| {
        let flag = validate::param_support(spec, caps)?;
        choices(spec.kind, flag, caps, models)
    });
    let (kind, min, max) = match spec.kind {
        Kind::Int { min, max } => (ValueKind::Int, Some(min), Some(max)),
        Kind::Float => (ValueKind::Float, None, None),
        Kind::Bool => (ValueKind::Bool, None, None),
        Kind::Enum => (ValueKind::Enum, None, None),
        Kind::Path => (ValueKind::Path, None, None),
        Kind::List => (ValueKind::List, None, None),
    };
    let known = caps.as_ref().ok();
    let scope = known.map_or(spec.scope, |caps| effective_scope(spec.scope, caps));
    Some(ControlView {
        param: c.param.to_string(),
        page: c.page,
        kind,
        step: c.step,
        min,
        max,
        scope: scope_name(scope).to_string(),
        value: p
            .params
            .get(c.param)
            .and_then(|v| serde_json::to_value(v).ok()),
        enabled: offered.is_ok(),
        note: known
            .filter(|_| offered.is_ok())
            .and_then(|caps| note(spec, caps)),
        reason: offered.as_ref().err().cloned(),
        choices: offered.unwrap_or_default(),
    })
}

/// Every control of the table for `p`; `models` are the files a path param may take.
pub fn controls_of(
    p: &Profile,
    caps: &Result<CapabilitySet, String>,
    models: &[String],
) -> Vec<ControlView> {
    CONTROLS
        .iter()
        .filter_map(|c| control_view(c, p, caps, models))
        .collect()
}
