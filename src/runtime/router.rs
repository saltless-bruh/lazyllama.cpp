//! What the router says about its models (REQ-RT-022/AC2) and what its `--help` says it can do.
//! The status format is the one in the captures under `tests/fixtures/captures`: every entry of
//! `GET /models` has `"status": {"value": "<state>", ...}`. Older builds, and the legacy form of
//! the fake runtime, send `"status": "<state>"`; both are read (fixes BD-32).
use serde_json::Value;

/// The states of a resident unit (Appendix E).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    Unloaded,
    Loading,
    Ready,
    Draining,
    Unloading,
    Failed,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ModelStateError {
    #[error("the model entry has no status")]
    NoStatus,
    #[error("the router reported the status {0:?}, which is not one of the known values")]
    Unknown(String),
}

/// One model as the router lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelState {
    pub id: String,
    pub state: Result<UnitState, ModelStateError>,
}

impl ModelState {
    /// The unit state of a model entry. Appendix E: `unloaded` and `sleeping` are UNLOADED;
    /// `loading` and `downloading` are LOADING; `loaded` is READY; `failed` is FAILED. A value
    /// that is none of these is an error, never a guess (INV-18).
    pub fn from_json(entry: &Value) -> Result<UnitState, ModelStateError> {
        let status = &entry["status"];
        let value = match status {
            Value::String(s) => s.as_str(),
            Value::Object(o) => o
                .get("value")
                .and_then(Value::as_str)
                .ok_or(ModelStateError::NoStatus)?,
            _ => return Err(ModelStateError::NoStatus),
        };
        match value {
            "unloaded" | "sleeping" => Ok(UnitState::Unloaded),
            "loading" | "downloading" => Ok(UnitState::Loading),
            "loaded" => Ok(UnitState::Ready),
            "failed" => Ok(UnitState::Failed),
            other => Err(ModelStateError::Unknown(other.into())),
        }
    }
}

/// Every entry of a `/models` or `/v1/models` body.
pub fn parse_models(body: &Value) -> Vec<ModelState> {
    body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["id"].as_str().filter(|s| !s.is_empty())?;
            Some(ModelState {
                id: id.to_string(),
                state: ModelState::from_json(m),
            })
        })
        .collect()
}

/// The ids of the models that are READY.
pub fn ready_ids(body: &Value) -> Vec<String> {
    parse_models(body)
        .into_iter()
        .filter(|m| m.state == Ok(UnitState::Ready))
        .map(|m| m.id)
        .collect()
}

/// The router features read from a runtime's `--help` text (the full capability probe is T4.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpFlags {
    /// Router mode with presets: `--models-preset` and `--models-max` are both listed.
    pub native_router: bool,
    /// `--no-models-autoload` is listed.
    pub no_autoload: bool,
}

impl HelpFlags {
    pub fn from_help(text: &str) -> HelpFlags {
        let lists = |flag: &str| {
            text.split(|c: char| c.is_whitespace() || c == ',')
                .any(|w| w == flag)
        };
        HelpFlags {
            native_router: lists("--models-preset") && lists("--models-max"),
            no_autoload: lists("--no-models-autoload"),
        }
    }
}
