//! In-memory v1 → v2 conversion of the fields v1 has. Writes nothing (REQ-MIG-007/AC7).
//! T4.6 replaces this with the full migration that also reads the router preset.

use super::schema::{ConfigV1, DEFAULT_CONTROL_PORT, DEFAULT_UPSTREAM_PORT, SCHEMA_VERSION_V2};
use super::schema_v2::{
    ConfigV2, DaemonCfg, LegacyV1, OracleCfg, SecurityCfg, StorageCfg, UpstreamCfg,
};
use super::schema_v2_defs::{Channel, Profile, RUNTIME_TYPE_LLAMA_CPP, RuntimeDef};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// The runtime id every v1 profile refers to: v1 has exactly one runtime.
pub const V1_RUNTIME_ID: &str = "default";

pub(crate) fn v1_to_v2_minimal(v1: ConfigV1) -> ConfigV2 {
    let mut runtimes = BTreeMap::new();
    let default_runtime = v1.llama_server.as_ref().map(|server| {
        runtimes.insert(
            V1_RUNTIME_ID.to_string(),
            RuntimeDef {
                kind: RUNTIME_TYPE_LLAMA_CPP.to_string(),
                server: PathBuf::from(server),
                bench: None,
                moe_trace: None,
                root: None,
                branch: None,
                repository: None,
                env: BTreeMap::new(),
                capability_overrides: BTreeMap::new(),
                channel: Channel::Stable,
            },
        );
        V1_RUNTIME_ID.to_string()
    });
    let offload_profiles: BTreeSet<String> = v1
        .profiles
        .iter()
        .filter(|(_, p)| p.offload)
        .map(|(id, _)| id.clone())
        .collect();
    let profiles = v1
        .profiles
        .into_iter()
        .map(|(id, p)| {
            let profile = Profile {
                runtime: V1_RUNTIME_ID.to_string(),
                model: PathBuf::from(p.model),
                extra_args: Vec::new(),
                process_env: BTreeMap::new(),
                serve: true,
                description: None,
                tags: Vec::new(),
                est_vram_gb: p.est_vram_gb,
                est_ram_gb: p.est_ram_gb,
                params: BTreeMap::new(),
            };
            (id, profile)
        })
        .collect();
    ConfigV2 {
        schema_version: SCHEMA_VERSION_V2,
        daemon: DaemonCfg {
            port: v1.control_port.unwrap_or(DEFAULT_CONTROL_PORT),
            default_runtime,
            fallback_profile: None,
            preload_profile: v1.preload_profile,
            runtime_process_mode: v1.runtime_process_mode,
            service_name: v1.service_name,
            max_body_bytes: v1
                .max_body_bytes
                .unwrap_or(DaemonCfg::default().max_body_bytes),
            allow_query_token: v1.allow_query_token.unwrap_or(false),
            timeouts: v1.timeouts,
            process: v1.process,
        },
        // v1 never required auth: a token was optional. v2's default does not apply to a v1 file.
        security: SecurityCfg {
            require_auth: false,
            control_token_env: v1.control_token_env,
            control_token_file: v1.control_token_file,
            client_key_env: v1.client_key_env,
            keys: Vec::new(),
        },
        storage: StorageCfg::default(),
        upstream: UpstreamCfg {
            port: v1.port.unwrap_or(DEFAULT_UPSTREAM_PORT),
            ..UpstreamCfg::default()
        },
        oracle: OracleCfg {
            reserve_vram_gb: v1.reserve_vram_gb,
            reserve_ram_gb: v1.reserve_ram_gb,
        },
        runtimes,
        profiles,
        helpers: BTreeMap::new(),
        remote: toml::Table::new(),
        scheduler: toml::Table::new(),
        telemetry: toml::Table::new(),
        legacy: LegacyV1 {
            host: v1.host,
            default_ngl: v1.default_ngl,
            default_ctx: v1.default_ctx,
            router_base: v1.router_base,
            router_ini: v1.router_ini,
            control_token: v1.control_token,
            infer_bearer: v1.infer_bearer,
            offload_profiles,
        },
    }
}
