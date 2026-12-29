//! What the daemon tells the TUI for F3 and F4 (REQ-TUI-003, -004). The daemon decides every
//! value here; a client only draws it.

use super::controls::{Page, Step};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One row of `GET /admin/models`: a profile, whether it can be used and the oracle's forecast.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRow {
    pub id: String,
    pub runtime: String,
    pub model: String,
    pub serve: bool,
    pub available: bool,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub oracle: Option<crate::model::oracle::OracleVerdict>,
    pub oracle_note: Option<String>,
}

/// What kind of value a control holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Int,
    Float,
    Bool,
    Enum,
    Path,
    List,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlView {
    pub param: String,
    pub page: Page,
    pub kind: ValueKind,
    pub step: Option<Step>,
    /// The sign limits of an integer (registry data).
    pub min: Option<i64>,
    pub max: Option<i64>,
    /// `model_reload` or `runtime_restart` (REQ-TUI-004/AC3).
    pub scope: String,
    /// The profile's value; `null` while the profile does not set the param.
    pub value: Option<Value>,
    pub enabled: bool,
    /// Why the control cannot be used.
    pub reason: Option<String>,
    /// What the operator has to know although the control can be used.
    #[serde(default)]
    pub note: Option<String>,
    pub choices: Vec<String>,
}

/// `GET /admin/tuner`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TunerView {
    /// `None` when there is no profile at all.
    pub profile: Option<String>,
    pub profiles: Vec<String>,
    pub runtime: Option<String>,
    /// Why nothing can be changed here; `None` when changes are possible.
    pub read_only: Option<String>,
    /// Whether the running runtime holds this profile's model now; `None`: not known.
    pub resident: Option<bool>,
    /// Why `resident` is not known.
    #[serde(default)]
    pub resident_reason: Option<String>,
    /// A change of the resident profile restarts the runtime, whatever its value: the runtime
    /// was rebuilt since the process started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restarts_on_change: bool,
    pub controls: Vec<ControlView>,
}
