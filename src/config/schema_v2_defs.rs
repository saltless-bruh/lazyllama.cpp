//! Config v2 definitions that name things: runtimes, profiles, helpers (REQ-RT-002, REQ-PROF-001,
//! REQ-CFG-014).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The only runtime `type` this release accepts (REQ-RT-002/AC1).
pub const RUNTIME_TYPE_LLAMA_CPP: &str = "llama.cpp";

#[derive(Deserialize, Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Testing,
}

/// `[runtimes.<id>]` (REQ-RT-002/AC1).
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDef {
    #[serde(rename = "type")]
    pub kind: String,
    pub server: PathBuf,
    pub bench: Option<PathBuf>,
    pub moe_trace: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub branch: Option<String>,
    pub repository: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub capability_overrides: BTreeMap<String, bool>,
    #[serde(default)]
    pub channel: Channel,
    /// The `[*]` section of the router preset this runtime is given: keys written for every
    /// model unless a model section sets the same key (REQ-CFG-010, T4.6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub preset_globals: BTreeMap<String, String>,
    /// The build that `runtime promote` replaced, for a rollback by hand (REQ-RT-013/AC2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousBuild>,
}

/// `[runtimes.<id>.previous]`: the keys of a runtime that a promotion replaces. One level only.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PreviousBuild {
    pub server: PathBuf,
    pub bench: Option<PathBuf>,
    pub moe_trace: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub branch: Option<String>,
    pub repository: Option<String>,
    #[serde(default)]
    pub capability_overrides: BTreeMap<String, bool>,
}

fn yes() -> bool {
    true
}

/// `[profiles.<id>]` or `profiles/<id>.toml` (REQ-PROF-001/AC1). Typed params are the flattened
/// remainder; the parameter registry (T4.3) checks their names and types.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct Profile {
    pub runtime: String,
    pub model: PathBuf,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub process_env: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub serve: bool,
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "estimate")]
    pub est_vram_gb: Option<f64>,
    #[serde(default, deserialize_with = "estimate")]
    pub est_ram_gb: Option<f64>,
    #[serde(flatten)]
    pub params: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HelperRole {
    Embedding,
    Rerank,
}

/// `[helpers.<id>]` (REQ-CFG-014/AC1).
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HelperDef {
    pub role: HelperRole,
    pub runtime: String,
    pub model: PathBuf,
    pub port: u16,
    pub threads: Option<u32>,
    pub ctx_size: Option<u32>,
    #[serde(default)]
    pub process_env: BTreeMap<String, String>,
}

/// A memory estimate of a profile: a number of 0 or more. NaN, an infinity or a negative number
/// would make the load gate refuse every load or let every load pass (INV-10).
pub(super) fn estimate<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    use serde::de::{Error, Unexpected};
    match Option::<f64>::deserialize(d)? {
        Some(v) if !(v.is_finite() && v >= 0.0) => Err(D::Error::invalid_value(
            Unexpected::Float(v),
            &"a number of 0 or more",
        )),
        v => Ok(v),
    }
}
