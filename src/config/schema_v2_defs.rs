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
    pub est_vram_gb: Option<f64>,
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
