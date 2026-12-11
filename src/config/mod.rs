//! Strict v1 config loader (REQ-CFG-001…005, REQ-CFG-007; INV-10). Parses with
//! `deny_unknown_fields`, reports `file:line:col`, the dotted key path, what was expected and
//! what was found, and never falls back to defaults on a malformed file.
//! Extracted from `config_v1` in T2.2: `schema` (types), `loader` (paths, parse, secrets),
//! `validation` (checks and diagnostics).
#![allow(
    clippy::result_large_err,
    reason = "ConfigError is a one-shot startup diagnostic; boxing it would only obscure the public fields"
)]

pub mod legacy;
mod loader;
mod schema;
mod validation;

pub use loader::{
    Env, client_bearer, expand_path, load, parse, resolve_control_token, resolve_path,
    validate_key_file,
};
pub use schema::{
    ConfigV1, DEFAULT_MAX_BODY_BYTES, HEALTH_PROBE_MS, Loaded, MODEL_LOAD_MS, ProcessCfg,
    ProcessMode, ProfileV1, SCHEMA_VERSION, SHUTDOWN_GRACE_MS, STARTUP_MS, Source,
    TUI_INPUT_LATENCY_MS, Timeouts,
};
pub use validation::ConfigError;
