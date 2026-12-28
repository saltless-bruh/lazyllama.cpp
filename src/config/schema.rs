//! Config schema types: the strict v1 shape, its defaults, and where a config was loaded from.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const SCHEMA_VERSION: u32 = 1;
/// The v2 schema version a v2 file declares (REQ-CFG-005/AC3).
pub const SCHEMA_VERSION_V2: u32 = 2;
/// §6 `daemon.port`: LazyLlama's own loopback listener (REQ-REM-001/AC1).
pub const DEFAULT_CONTROL_PORT: u16 = 8765;
/// §6 `upstream.port`: the runtime's loopback listener (REQ-REM-001/AC1).
pub const DEFAULT_UPSTREAM_PORT: u16 = 8080;
/// §6 default for `max_body_bytes` (32 MiB); consumed by the proxy body limit (REQ-PRX-017).
pub const DEFAULT_MAX_BODY_BYTES: u64 = 33_554_432;
/// How much of a refused, over-limit body is still read and thrown away, so that a client which
/// reads only after it has sent all gets its 413 and not a broken pipe (REQ-PRX-017/AC1): four
/// times the default limit.
pub const REFUSED_BODY_DRAIN_BYTES: u64 = 4 * DEFAULT_MAX_BODY_BYTES;
/// The longest time that such a body is read for, so that a slow client cannot hold the request.
pub const REFUSED_BODY_DRAIN_MS: u64 = 10_000;
/// §6 `shutdown_grace_ms`: how long in-flight requests may finish after SIGTERM (REQ-PRX-012).
pub const SHUTDOWN_GRACE_MS: u64 = 30_000;
/// §6 `listener.max_connections`: open connections on the TCP listener.
pub const MAX_CONNECTIONS: usize = 256;
/// §6 `listener.request_head_ms`: time to receive a request head on the TCP listener.
pub const REQUEST_HEAD_MS: u64 = 10_000;
/// §6 `listener.idle_connection_ms`: a kept-alive connection with no next request is closed.
pub const IDLE_CONNECTION_MS: u64 = 120_000;
/// §6 `listener.request_body_idle_ms`: a request body that sends no data for this long is ended.
pub const REQUEST_BODY_IDLE_MS: u64 = 30_000;
/// §6 `proxy.max_buffered_bytes`: request bodies in memory, all requests together.
pub const MAX_BUFFERED_BYTES: u64 = 268_435_456;
/// §6 `proxy.client_stall_ms`: a client that takes no response data for this long is given up.
pub const CLIENT_STALL_MS: u64 = 300_000;
/// §6 `timeouts.health_probe_ms`: one runtime `/health` probe (REQ-RT-016).
pub const HEALTH_PROBE_MS: u64 = 2_000;
/// Characters of the server's SHA-256 that `/v1/status` shows (REQ-PRX-015/AC1).
pub const HASH_PREFIX_CHARS: usize = 12;
/// §6 `timeouts.model_load_ms`: how long a runtime start may take to become healthy.
pub const MODEL_LOAD_MS: u64 = 300_000;
/// `max_tokens` of the validation chat: enough for one delta, also from a reasoning model.
pub const SMOKE_MAX_TOKENS: u32 = 32;
/// Ports tried for a scratch runtime when another process takes the chosen one.
pub const SCRATCH_PORT_ATTEMPTS: u32 = 3;
/// Pause between two `/health` probes while a scratch runtime starts.
pub const SCRATCH_HEALTH_POLL_MS: u64 = 100;
/// §6 recovery.backoff_initial_ms: first wait before a crashed runtime restarts.
pub const RECOVERY_BACKOFF_INITIAL_MS: u64 = 2_000;
/// §6 recovery.backoff_max_ms: the cap on that wait.
pub const RECOVERY_BACKOFF_MAX_MS: u64 = 60_000;
/// §6 `nfr.startup_ms`: daemon start to first accepted connection (REQ-NFR-004).
pub const STARTUP_MS: u64 = 2_000;
/// §6 `nfr.tui_input_latency_ms`: key press to render (REQ-NFR-003).
pub const TUI_INPUT_LATENCY_MS: u64 = 100;

#[derive(Deserialize, Serialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConfigV1 {
    pub schema_version: Option<u32>,
    pub port: Option<u16>,
    pub host: Option<String>,
    pub service_name: Option<String>,
    pub default_ngl: Option<i32>,
    pub default_ctx: Option<i32>,
    pub control_port: Option<u16>,
    pub control_token: Option<String>,
    pub control_token_env: Option<String>,
    pub control_token_file: Option<String>,
    pub router_base: Option<String>,
    pub infer_bearer: Option<String>,
    pub reserve_vram_gb: Option<f64>,
    pub reserve_ram_gb: Option<f64>,
    pub router_ini: Option<String>,
    pub client_key_env: Option<String>,
    pub allow_query_token: Option<bool>,
    pub max_body_bytes: Option<u64>,
    /// `managed` (the daemon starts and owns `llama_server`) or `external` (systemd owns it).
    /// Unset: managed when `llama_server` is set, else external (REQ-SVC-001/AC2).
    pub runtime_process_mode: Option<ProcessMode>,
    /// The `llama-server` executable for managed mode.
    pub llama_server: Option<String>,
    /// A profile the daemon loads at startup (REQ-DMN-012); unset: models load on first request.
    /// P4's migration maps it to `daemon.preload_profile`.
    pub preload_profile: Option<String>,
    #[serde(default)]
    pub timeouts: Timeouts,
    #[serde(default)]
    pub process: ProcessCfg,
    #[serde(default)]
    pub profiles: BTreeMap<String, ProfileV1>,
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProcessMode {
    Managed,
    External,
}

/// §6 defaults: connect 5 000 ms, first byte 600 000 ms, idle between chunks 120 000 ms.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Timeouts {
    pub connect_ms: u64,
    pub first_byte_ms: u64,
    pub idle_ms: u64,
}
impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect_ms: 5_000,
            first_byte_ms: 600_000,
            idle_ms: 120_000,
        }
    }
}

/// §6 default: `process.term_grace_ms` 5 000.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ProcessCfg {
    pub term_grace_ms: u64,
}
impl Default for ProcessCfg {
    fn default() -> Self {
        Self {
            term_grace_ms: 5_000,
        }
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileV1 {
    pub model: String,
    #[serde(default)]
    pub offload: bool,
    #[serde(default, deserialize_with = "super::schema_v2_defs::estimate")]
    pub est_vram_gb: Option<f64>,
    #[serde(default, deserialize_with = "super::schema_v2_defs::estimate")]
    pub est_ram_gb: Option<f64>,
}

/// Which file schema a config was written in; both load into `ConfigV2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaVersion {
    V1,
    V2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Flag,
    Xdg,
    Home,
    Defaults,
}
impl Source {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Source::Flag => "--config",
            Source::Xdg => "$XDG_CONFIG_HOME",
            Source::Home => "~/.config",
            Source::Defaults => "defaults",
        }
    }
}

#[derive(Debug, Clone)]
#[allow(
    dead_code,
    reason = "path/source are read by tests and by the daemon status work in later tasks; main logs `notes`"
)]
pub struct Loaded {
    pub config: super::schema_v2::ConfigV2,
    pub version: SchemaVersion,
    pub path: PathBuf,
    pub source: Source,
    /// Lines the caller logs at startup (resolved path, defaults notice, deprecations).
    pub notes: Vec<String>,
}
