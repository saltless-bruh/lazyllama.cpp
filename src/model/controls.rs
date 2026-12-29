//! The tuner's controls (REQ-TUI-004): what a control is and what Left and Right do to its
//! value. The rows are registry data (`param_table.rs`). A value is `None` while the profile
//! does not set the param: the runtime's default applies and no number is made up (INV-18).

use super::params::Kind;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use super::param_table::CONTROLS;

/// The tuner page of a control. The MoE page arrives in P8 (REQ-TUI-004/AC4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    Compute,
    ContextKv,
    Speculation,
    Server,
}

pub const PAGES: [Page; 4] = [
    Page::Compute,
    Page::ContextKv,
    Page::Speculation,
    Page::Server,
];

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Page::Compute => "Compute",
            Page::ContextKv => "Context/KV",
            Page::Speculation => "Speculation",
            Page::Server => "Server",
        }
    }
}

/// How a number moves.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Add(i64),
    /// Doubles and halves; the value is where an unset param starts.
    Double(i64),
    AddFloat(f64),
}

/// One control: one registry param, its page and, for a number, its step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Control {
    pub param: &'static str,
    pub page: Page,
    pub step: Option<Step>,
}

pub(super) const fn control(param: &'static str, page: Page, step: Option<Step>) -> Control {
    Control { param, page, step }
}

/// What a control needs to move its value.
#[derive(Debug, Clone, Copy)]
pub struct Range<'a> {
    pub kind: Kind,
    pub step: Option<Step>,
    /// The values of an enum or path param; empty for the other kinds.
    pub choices: &'a [String],
}

/// The value after one press of Right (`up`) or Left. `None` is "not set", which every control
/// can go back to. A switch has only "default" and "on": `false` writes no flag, so it would
/// look like a setting and change nothing.
pub fn step_value(range: Range<'_>, value: Option<&Value>, up: bool) -> Option<Value> {
    match range.kind {
        Kind::Bool => value
            .is_none_or(|v| v == &Value::Bool(false))
            .then_some(Value::Bool(true)),
        Kind::Enum | Kind::Path => cycle(range.choices, value, up),
        Kind::Int { min, max } => step_int(range.step, value.and_then(Value::as_i64), up, min, max),
        Kind::Float => step_float(range.step, value.and_then(Value::as_f64), up),
        Kind::List => value.cloned(),
    }
}

/// Through "not set" and every choice, in both directions.
fn cycle(choices: &[String], value: Option<&Value>, up: bool) -> Option<Value> {
    let n = choices.len() + 1;
    let at = value
        .and_then(Value::as_str)
        .and_then(|v| choices.iter().position(|c| c == v))
        .map_or(0, |i| i + 1);
    let next = if up { at + 1 } else { at + n - 1 } % n;
    next.checked_sub(1)
        .and_then(|i| choices.get(i))
        .map(|c| Value::String(c.clone()))
}

fn step_int(step: Option<Step>, value: Option<i64>, up: bool, min: i64, max: i64) -> Option<Value> {
    let next = match (step?, value) {
        // Left on an unset number keeps "default": a limit is not a value anybody chose
        (Step::Add(by) | Step::Double(by), None) => up.then(|| by.clamp(min, max)),
        (Step::AddFloat(_), None) => None,
        (Step::Add(by), Some(v)) if up => Some(v.saturating_add(by).min(max)),
        (Step::Add(by), Some(v)) => (v > min).then(|| v.saturating_sub(by).max(min)),
        (Step::Double(by), Some(v)) if up => {
            let doubled = if v > 0 { v.saturating_mul(2) } else { by };
            Some(doubled.clamp(min, max))
        }
        (Step::Double(_), Some(v)) => (v > 1).then(|| (v / 2).max(min)),
        (Step::AddFloat(_), Some(v)) => Some(v),
    };
    next.map(Value::from)
}

fn step_float(step: Option<Step>, value: Option<f64>, up: bool) -> Option<Value> {
    let Some(Step::AddFloat(by)) = step else {
        return value.map(Value::from);
    };
    let next = match value {
        None => up.then_some(by),
        Some(v) if up => Some(v + by),
        Some(v) => Some(v - by).filter(|n| *n > 0.0),
    };
    next.map(Value::from)
}
