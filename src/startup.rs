//! Daemon start-up pieces: settings from config, environment and flags; preflight; host probe;
//! the control API built from settings.
use crate::cli::Cli;
use crate::config::{self, ConfigV2};
use crate::events::Event;
use crate::telemetry::{
    nvidia_smi::{GpuProbe, NVIDIA_SMI, probe_device},
    system::{HostInfo, host_info, host_system},
};
use crate::{control_api, proxy_stream, service};
use std::collections::HashMap;
use tokio::sync::mpsc;

/// Settings resolved from the config file, the environment and the CLI flags.
pub(crate) struct Settings {
    pub(crate) toml_conf: ConfigV2,
    pub(crate) config_notes: Vec<String>,
    pub(crate) control_token: Option<String>,
    /// `[[security.keys]]` with their secrets read (REQ-SEC-014).
    pub(crate) keys: Vec<config::ResolvedKey>,
    /// The `--config` flag, so a reload reads the same file.
    pub(crate) config_flag: Option<std::path::PathBuf>,
    pub(crate) proxy_limits: proxy_stream::ProxyLimits,
    pub(crate) port: u16,
    pub(crate) host: String,
    pub(crate) service_name: String,
    pub(crate) ngl: i32,
    pub(crate) ctx: i32,
}

/// What the host and GPU probe found.
pub(crate) struct HostScan {
    pub(crate) info: HostInfo,
    pub(crate) gpu_name: String,
    pub(crate) vram_total: f64,
    pub(crate) has_nvidia: bool,
    pub(crate) gpu_probe_note: Option<String>,
}

/// Does this daemon own the profiles' model files? Yes when it manages the runtime, also when
/// it reads the operator's v1 `router_ini`. In external mode (no managed runtime) another
/// process loads them: their paths are labels, and a missing file is not judged
/// (REQ-PROF-010/AC1 as amended in r2.11, CR-17).
fn owns_model_files(managed: bool) -> bool {
    managed
}

/// Oracle and availability metadata per profile, in the shape `control_api` consumes.
pub(crate) fn profile_metas(
    cfg: &ConfigV2,
    managed: bool,
) -> HashMap<String, control_api::ProfileMeta> {
    cfg.profiles
        .iter()
        .map(|(id, p)| {
            (
                id.clone(),
                control_api::ProfileMeta {
                    model: p.model.to_string_lossy().into_owned(),
                    offload: cfg.legacy.offload_profiles.contains(id),
                    est_vram_gb: p.est_vram_gb,
                    est_ram_gb: p.est_ram_gb,
                    serve: p.serve,
                    profile: Some(p.clone()),
                    files_authoritative: owns_model_files(managed),
                    server: cfg.runtimes.get(&p.runtime).map(|r| r.server.clone()),
                    runtime: cfg.runtimes.get(&p.runtime).cloned(),
                },
            )
        })
        .collect()
}

/// Load and validate the configuration; exits the process on invalid config or a bad HTTP setup.
pub(crate) fn load_settings(cli: Cli) -> Settings {
    // 0. Parse Command Line Arguments (done by the caller)
    let config_flag = cli.config.clone();
    let loaded = match config::load(cli.config.as_deref(), &|k| std::env::var(k).ok()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{e}");
            std::process::exit(2); // before any listener, task, or child (REQ-CFG-003/AC1)
        }
    };
    for n in &loaded.notes {
        eprintln!("lazyllama: {n}"); // REQ-CFG-001/AC2
    }
    let mut config_notes = loaded.notes.clone();
    let mut toml_conf = loaded.config;
    let mut token_notes = Vec::new();
    let control_token = match config::resolve_control_token_v2(
        &toml_conf,
        &loaded.path,
        &|k| std::env::var(k).ok(),
        &mut token_notes,
    ) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{e}");
            std::process::exit(2); // REQ-SEC-003/AC2
        }
    };
    let keys = match config::resolve_keys(&toml_conf, &loaded.path, &|k| std::env::var(k).ok()) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{e}");
            std::process::exit(2); // REQ-SEC-014: a key without its secret is a config error
        }
    };
    if let Err(e) = upstream_key(&mut toml_conf, &loaded.path, &mut token_notes) {
        eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{e}");
        std::process::exit(2); // REQ-SEC-003/AC2
    }
    for n in &token_notes {
        eprintln!("lazyllama: {n}");
    }
    config_notes.extend(token_notes);
    let proxy_limits = proxy_stream::ProxyLimits::from_config(
        &toml_conf.daemon.timeouts,
        Some(toml_conf.daemon.max_body_bytes),
    );
    if let Err(e) = proxy_stream::upstream_client(&proxy_limits) {
        eprintln!("lazyllama: {e}"); // before any listener or the terminal (REQ-ERR-005/AC1)
        std::process::exit(1);
    }

    // 1. Load Configuration
    let port = cli.port.unwrap_or(toml_conf.upstream.port);
    let host = cli
        .host
        .or(toml_conf.legacy.host.clone())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let service_name = cli
        .service_name
        .or(toml_conf.daemon.service_name.clone())
        .unwrap_or_else(|| "llama-router".to_string());
    let ngl = toml_conf.legacy.default_ngl.unwrap_or(33);
    let ctx = toml_conf.legacy.default_ctx.unwrap_or(8192);
    Settings {
        toml_conf,
        config_notes,
        control_token,
        keys,
        config_flag,
        proxy_limits,
        port,
        host,
        service_name,
        ngl,
        ctx,
    }
}

/// External mode: the router's key from its source, kept where the v1 `infer_bearer` is, so
/// every call to the router sends it. Managed mode makes its own key and reads no source.
fn upstream_key(
    cfg: &mut ConfigV2,
    path: &std::path::Path,
    notes: &mut Vec<String>,
) -> Result<(), Box<config::ConfigError>> {
    let managed = matches!(
        crate::runtime::effective_mode(cfg, "").0,
        crate::runtime::Mode::Managed { .. }
    );
    if !managed {
        let env = |k: &str| std::env::var(k).ok();
        cfg.legacy.infer_bearer =
            config::resolve_upstream_key(cfg, path, &env, notes).map_err(Box::new)?;
    } else if cfg.upstream.api_key_env.is_some() || cfg.upstream.api_key_file.is_some() {
        notes.push(
            "upstream.api_key_env / api_key_file is not used in managed mode: the daemon makes \
             its own key at each start"
                .into(),
        );
    }
    Ok(())
}

/// Enforce pre-flight checks; exits the process when a required tool is missing.
pub(crate) fn preflight() {
    if let Err(e) = service::preflight::check_dependencies() {
        eprintln!("\n[!] LAZYLLAMA BOOT SEQUENCE HALTED");
        eprintln!("[!] {}", e);
        eprintln!(
            "[!] Please install the required packages (e.g., 'iproute2', 'psmisc', 'systemd') and try again.\n"
        );
        std::process::exit(1);
    }
}

/// CPU and RAM, and the number of processes that the read of them listed: none. sysinfo reads
/// /proc and /sys synchronously: it runs on the blocking pool.
async fn read_host() -> (HostInfo, usize) {
    tokio::task::spawn_blocking(|| {
        let sys = host_system();
        (host_info(&sys), sys.processes().len())
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

/// Pre-flight hardware scan: CPU, RAM and the NVIDIA GPU.
pub(crate) async fn scan_host() -> HostScan {
    let (info, _) = read_host().await;

    // Probing for NVIDIA GPU. `has_nvidia` only when the card's name and total VRAM were
    // actually read; otherwise the reason is logged and the GPU panes say n/a (INV-18).
    let mut gpu_name = "NO NVIDIA GPU DETECTED".to_string();
    let mut vram_total = 0.0; // unknown; never shown while has_nvidia is false
    let mut has_nvidia = false;
    let mut gpu_probe_note = None;

    match probe_device(NVIDIA_SMI).await {
        GpuProbe::Found {
            name,
            vram_total_gb: total_gb,
        } => {
            gpu_name = name;
            vram_total = total_gb;
            has_nvidia = true;
        }
        // Not installed: a CPU-only host is legitimate, the header already says so.
        GpuProbe::NotInstalled => {}
        GpuProbe::Failed(note) => gpu_probe_note = Some(note),
    }
    HostScan {
        info,
        gpu_name,
        vram_total,
        has_nvidia,
        gpu_probe_note,
    }
}

/// Build the control API from settings (shared by the v0.2 start-up and the daemon).
pub(crate) fn control_api(
    s: &Settings,
    tx: &mpsc::Sender<Event>,
) -> Result<control_api::ControlApi, String> {
    let conf = &s.toml_conf;
    control_api::ControlApi::new(
        profile_metas(
            conf,
            matches!(
                crate::runtime::effective_mode(conf, &s.service_name).0,
                crate::runtime::Mode::Managed { .. }
            ),
        ),
        conf.legacy
            .router_base
            .clone()
            .unwrap_or_else(|| format!("http://{}:{}", s.host, s.port)),
        conf.legacy.infer_bearer.clone(),
        s.control_token.clone(),
        conf.oracle.reserve_vram_gb.unwrap_or(0.8),
        conf.oracle.reserve_ram_gb.unwrap_or(1.0),
        tx.clone(),
    )
    .and_then(|c| {
        c.allow_query_token(conf.daemon.allow_query_token)
            .limits(s.proxy_limits)
    })
}

/// The `allow_query_token` warning, when it applies.
pub(crate) fn query_token_warning(s: &Settings) -> Option<&'static str> {
    s.toml_conf.daemon.allow_query_token.then_some(
        "lazyllama: security: allow_query_token=true — ?token= is accepted on GET /v1/ensure/stream only; the value is redacted in logs",
    )
}

#[cfg(test)]
mod tests {
    /// Verifies: REQ-NFR-004/AC1
    ///
    /// The read that the daemon makes before it binds lists no process.
    #[tokio::test]
    async fn the_host_read_of_the_start_up_scan_lists_no_process() {
        let (info, processes) = super::read_host().await;
        assert_eq!(processes, 0);
        assert!(!info.cpu_name.is_empty());
    }
}
