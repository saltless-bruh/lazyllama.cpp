//! Config schema v2: the one config type the program reads after the loader (REQ-CFG-008/AC1).
//! A v1 file converts in memory into this type (`from_v1`).

use super::schema::{
    DEFAULT_CONTROL_PORT, DEFAULT_MAX_BODY_BYTES, DEFAULT_UPSTREAM_PORT, ProcessCfg, ProcessMode,
    SCHEMA_VERSION_V2, Timeouts,
};
use super::schema_v2_defs::{HelperDef, Profile, RuntimeDef};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct DaemonCfg {
    pub port: u16,
    pub default_runtime: Option<String>,
    pub fallback_profile: Option<String>,
    pub preload_profile: Option<String>,
    pub runtime_process_mode: Option<ProcessMode>,
    pub service_name: Option<String>,
    pub max_body_bytes: u64,
    pub allow_query_token: bool,
    pub timeouts: Timeouts,
    pub process: ProcessCfg,
}
impl Default for DaemonCfg {
    fn default() -> Self {
        Self {
            port: DEFAULT_CONTROL_PORT,
            default_runtime: None,
            fallback_profile: None,
            preload_profile: None,
            runtime_process_mode: None,
            service_name: None,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            allow_query_token: false,
            timeouts: Timeouts::default(),
            process: ProcessCfg::default(),
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum KeyScope {
    Inference,
    Admin,
}

/// `[[security.keys]]` (REQ-SEC-014/AC1): a secret is named by `env` or `file`, never inline.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KeyDef {
    pub label: String,
    pub scope: KeyScope,
    pub env: Option<String>,
    pub file: Option<String>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SecurityCfg {
    /// §6 default `true` in v2 (REQ-SEC-002/AC1).
    pub require_auth: bool,
    pub control_token_env: Option<String>,
    pub control_token_file: Option<String>,
    pub client_key_env: Option<String>,
    pub keys: Vec<KeyDef>,
}
impl Default for SecurityCfg {
    fn default() -> Self {
        Self {
            require_auth: true,
            control_token_env: None,
            control_token_file: None,
            client_key_env: None,
            keys: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct UpstreamCfg {
    pub port: u16,
    pub api_key_env: Option<String>,
    pub api_key_file: Option<String>,
}
impl Default for UpstreamCfg {
    fn default() -> Self {
        Self {
            port: DEFAULT_UPSTREAM_PORT,
            api_key_env: None,
            api_key_file: None,
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OracleCfg {
    pub reserve_vram_gb: Option<f64>,
    pub reserve_ram_gb: Option<f64>,
}

#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StorageCfg {
    pub data_dir: Option<PathBuf>,
}

/// Settings only a v1 file carries. The P3 daemon still reads them; they are in-memory only
/// (a v2 file cannot set them) and go away as the runtime manager lands (T4.4, T4.6).
#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct LegacyV1 {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ngl: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ctx: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub router_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub router_ini: Option<String>,
    /// Deprecated literal secrets (REQ-SEC-003/AC4); `config check` redacts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub infer_bearer: Option<String>,
    /// Profiles with the v1 `offload = true` flag.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub offload_profiles: BTreeSet<String>,
}
impl LegacyV1 {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ConfigV2 {
    pub schema_version: u32,
    pub daemon: DaemonCfg,
    pub security: SecurityCfg,
    pub storage: StorageCfg,
    pub upstream: UpstreamCfg,
    pub oracle: OracleCfg,
    pub runtimes: BTreeMap<String, RuntimeDef>,
    pub profiles: BTreeMap<String, Profile>,
    pub helpers: BTreeMap<String, HelperDef>,
    /// Accepted with no keys until P9, P6, P5 define them (REQ-CFG-008/AC1).
    pub remote: toml::Table,
    pub scheduler: toml::Table,
    pub telemetry: toml::Table,
    #[serde(skip_deserializing, skip_serializing_if = "LegacyV1::is_empty")]
    pub legacy: LegacyV1,
}
impl Default for ConfigV2 {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION_V2,
            daemon: DaemonCfg::default(),
            security: SecurityCfg::default(),
            storage: StorageCfg::default(),
            upstream: UpstreamCfg::default(),
            oracle: OracleCfg::default(),
            runtimes: BTreeMap::new(),
            profiles: BTreeMap::new(),
            helpers: BTreeMap::new(),
            remote: toml::Table::new(),
            scheduler: toml::Table::new(),
            telemetry: toml::Table::new(),
            legacy: LegacyV1::default(),
        }
    }
}

impl ConfigV2 {
    /// `daemon.default_runtime`, else the only runtime when there is exactly one.
    pub fn default_runtime(&self) -> Option<(&str, &RuntimeDef)> {
        match &self.daemon.default_runtime {
            Some(id) => self.runtimes.get_key_value(id),
            None if self.runtimes.len() == 1 => self.runtimes.iter().next(),
            None => None,
        }
        .map(|(k, v)| (k.as_str(), v))
    }
}
