//! Strict v1 config loader (REQ-CFG-001…005, REQ-CFG-007; INV-10). Parses with
//! `deny_unknown_fields`, reports `file:line:col`, the dotted key path, what was expected and
//! what was found, and never falls back to defaults on a malformed file.
//! Extracted from `config_v1` in T2.2: `schema` (types), `loader` (paths, parse, secrets),
//! `validation` (checks and diagnostics).
#![allow(
    clippy::result_large_err,
    reason = "ConfigError is a one-shot startup diagnostic; boxing it would only obscure the public fields"
)]

mod availability;
mod found;
mod ini;
mod keys;
pub mod legacy;
mod loader;
pub mod migrate;
mod migrate_profiles;
mod migrate_write;
pub mod param_write;
mod profile_files;
mod profile_params;
pub mod profile_write;
pub mod promote_write;
pub mod reload;
mod schema;
mod schema_v2;
mod schema_v2_defs;
mod secret_literal;
mod secret_source;
mod toml_comments;
mod validation;
mod validation_v2;

/// The v2 schema types under their design name, `config::v2`.
pub mod v2 {
    pub use super::schema_v2::*;
    pub use super::schema_v2_defs::*;
}

pub use availability::{
    Availability, Check, MODEL_NOT_FOUND, RUNTIME_NOT_FOUND, Unavailable, availability,
    profile_check,
};
pub(crate) use ini::{secret_key, secret_option};
pub use keys::{ResolvedKey, resolve_keys};
pub use loader::{
    Env, client_bearer, expand_path, load, parse, parse_v2, resolve_path, validate_key_file,
};
pub use schema::{
    CLIENT_STALL_MS, ConfigV1, DEFAULT_CONTROL_PORT, DEFAULT_MAX_BODY_BYTES, DEFAULT_UPSTREAM_PORT,
    HASH_PREFIX_CHARS, HEALTH_PROBE_MS, IDLE_CONNECTION_MS, Loaded, MAX_BUFFERED_BYTES,
    MAX_CONNECTIONS, MODEL_LOAD_MS, ProcessCfg, ProcessMode, ProfileV1,
    RECOVERY_BACKOFF_INITIAL_MS, RECOVERY_BACKOFF_MAX_MS, REFUSED_BODY_DRAIN_BYTES,
    REFUSED_BODY_DRAIN_MS, REQUEST_BODY_IDLE_MS, REQUEST_HEAD_MS, SCHEMA_VERSION,
    SCHEMA_VERSION_V2, SCRATCH_HEALTH_POLL_MS, SCRATCH_PORT_ATTEMPTS, SHUTDOWN_GRACE_MS,
    SMOKE_MAX_TOKENS, STARTUP_MS, SchemaVersion, Source, TUI_INPUT_LATENCY_MS, Timeouts,
};
pub(crate) use secret_literal::literal as literal_secret;
pub use secret_source::{resolve_control_token, resolve_control_token_v2, resolve_upstream_key};
pub use v2::{
    Channel, ConfigV2, DaemonCfg, HelperDef, HelperRole, KeyDef, KeyScope, LegacyV1, OracleCfg,
    PreviousBuild, Profile, RuntimeDef, SecurityCfg, StorageCfg, UpstreamCfg,
};
pub use validation::ConfigError;
pub(crate) use validation::closest;
pub(crate) use validation_v2::id_ok;
pub use validation_v2::validate_v2;
