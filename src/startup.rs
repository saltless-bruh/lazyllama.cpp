//! Start-up: config, preflight, host probe, app state, background producers, then the TUI.
use crate::app::App;
use crate::cli::Cli;
use crate::config::{self, ConfigV1};
use crate::events::Event;
use crate::telemetry::{
    self,
    nvidia_smi::{GpuProbe, NVIDIA_SMI, probe_device},
    system::{HostInfo, host_info},
};
use crate::{auth, control_api, proxy_stream, service, tui};
use std::collections::HashMap;
use std::sync::Arc;
use sysinfo::{CpuRefreshKind, System};
use tokio::sync::mpsc;

type BoxError = Box<dyn std::error::Error>;

/// Settings resolved from the config file, the environment and the CLI flags.
pub(crate) struct Settings {
    pub(crate) toml_conf: ConfigV1,
    pub(crate) config_notes: Vec<String>,
    pub(crate) control_token: Option<String>,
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

/// Oracle metadata per profile, in the shape `control_api` consumes.
pub(crate) fn profile_metas(cfg: &config::ConfigV1) -> HashMap<String, control_api::ProfileMeta> {
    cfg.profiles
        .iter()
        .map(|(id, p)| {
            (
                id.clone(),
                control_api::ProfileMeta {
                    model: p.model.clone(),
                    offload: p.offload,
                    est_vram_gb: p.est_vram_gb,
                    est_ram_gb: p.est_ram_gb,
                },
            )
        })
        .collect()
}

/// Run Saltnitor: everything between flag parsing and the TUI's exit.
pub async fn run(cli: Cli) -> Result<(), BoxError> {
    // Config, PATH and history reads are blocking file I/O: keep them off the async workers.
    let settings = tokio::task::spawn_blocking(move || {
        let settings = load_settings(cli);
        preflight();
        settings
    })
    .await?;
    let scan = scan_host().await;
    let (settings, mut app) = tokio::task::spawn_blocking(move || {
        let app = build_app(&settings, &scan);
        (settings, app)
    })
    .await?;
    let (tx, rx) = mpsc::channel::<Event>(100);
    let ctx = tui::dispatch::DispatchCtx { tx: tx.clone() };
    spawn_control_api(&settings, &mut app, &tx)?;
    spawn_producers(&settings, &app, &tx);
    tui::run(app, rx, ctx).await?;
    Ok(())
}

/// Load and validate the configuration; exits the process on invalid config or a bad HTTP setup.
pub(crate) fn load_settings(cli: Cli) -> Settings {
    // 0. Parse Command Line Arguments (done by the caller)
    let loaded = match config::load(cli.config.as_deref(), &|k| std::env::var(k).ok()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("saltnitor: invalid config (CONFIG_INVALID)\n{e}");
            std::process::exit(2); // before any listener, task, or child (REQ-CFG-003/AC1)
        }
    };
    for n in &loaded.notes {
        eprintln!("saltnitor: {n}"); // REQ-CFG-001/AC2
    }
    let mut config_notes = loaded.notes.clone();
    let toml_conf = loaded.config;
    let mut token_notes = Vec::new();
    let control_token = match config::resolve_control_token(
        &toml_conf,
        &loaded.path,
        &|k| std::env::var(k).ok(),
        &mut token_notes,
    ) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("saltnitor: invalid config (CONFIG_INVALID)\n{e}");
            std::process::exit(2); // REQ-SEC-003/AC2
        }
    };
    for n in &token_notes {
        eprintln!("saltnitor: {n}");
    }
    config_notes.extend(token_notes);
    let proxy_limits =
        proxy_stream::ProxyLimits::from_config(&toml_conf.timeouts, toml_conf.max_body_bytes);
    if let Err(e) = proxy_stream::upstream_client(&proxy_limits) {
        eprintln!("saltnitor: {e}"); // before any listener or the terminal (REQ-ERR-005/AC1)
        std::process::exit(1);
    }

    // 1. Load Configuration
    let port = cli.port.or(toml_conf.port).unwrap_or(8080);
    let host = cli
        .host
        .or(toml_conf.host.clone())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let service_name = cli
        .service_name
        .or(toml_conf.service_name.clone())
        .unwrap_or_else(|| "llama-router".to_string());
    let ngl = toml_conf.default_ngl.unwrap_or(33);
    let ctx = toml_conf.default_ctx.unwrap_or(8192);
    Settings {
        toml_conf,
        config_notes,
        control_token,
        proxy_limits,
        port,
        host,
        service_name,
        ngl,
        ctx,
    }
}

/// Enforce pre-flight checks; exits the process when a required tool is missing.
pub(crate) fn preflight() {
    if let Err(e) = service::preflight::check_dependencies() {
        eprintln!("\n[!] SALTNITOR BOOT SEQUENCE HALTED");
        eprintln!("[!] {}", e);
        eprintln!(
            "[!] Please install the required packages (e.g., 'iproute2', 'psmisc', 'systemd') and try again.\n"
        );
        std::process::exit(1);
    }
}

/// Pre-flight hardware scan: CPU, RAM and the NVIDIA GPU.
pub(crate) async fn scan_host() -> HostScan {
    // sysinfo's full scan reads /proc and /sys synchronously: run it on the blocking pool.
    let info = tokio::task::spawn_blocking(|| {
        let mut sys = System::new_all();
        sys.refresh_cpu_specifics(CpuRefreshKind::everything());
        sys.refresh_memory();

        // Get Dynamic CPU & RAM
        host_info(&sys)
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));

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

/// Application State: host facts, effective settings and the start-up log lines.
fn build_app(s: &Settings, scan: &HostScan) -> App {
    let conf = &s.toml_conf;
    let mut app = App::new(
        scan.info.cpu_name.clone(),
        scan.info.cpu_cores,
        scan.info.ram_total_gb,
        scan.gpu_name.clone(),
        scan.vram_total,
        scan.has_nvidia,
        s.host.clone(),
        s.port,
        s.service_name.clone(),
        s.ngl,
        s.ctx,
    );
    app.router_ini = conf.router_ini.clone();
    app.term_grace_ms = conf.process.term_grace_ms;
    app.control_port = conf.control_port.unwrap_or(8765);
    app.client_bearer = config::client_bearer(conf.client_key_env.as_deref());
    app.infer_bearer = conf.infer_bearer.clone();
    app.redactor = auth::Redactor::new(
        [
            s.control_token.clone(),
            conf.infer_bearer.clone(),
            app.client_bearer.clone(),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
    for n in &s.config_notes {
        app.add_log(format!(">>> CONFIG: {n}"));
    }
    if let Some(note) = &scan.gpu_probe_note {
        app.add_log(format!(">>> {note}"));
        app.last_error = Some(format!("gpu: {note}"));
    }
    app
}

/// Build the control API from settings (shared by the v0.2 start-up and the daemon).
pub(crate) fn control_api(
    s: &Settings,
    tx: &mpsc::Sender<Event>,
) -> Result<control_api::ControlApi, String> {
    let conf = &s.toml_conf;
    control_api::ControlApi::new(
        profile_metas(conf),
        conf.router_base
            .clone()
            .unwrap_or_else(|| format!("http://{}:{}", s.host, s.port)),
        conf.infer_bearer.clone(),
        s.control_token.clone(),
        conf.reserve_vram_gb.unwrap_or(0.8),
        conf.reserve_ram_gb.unwrap_or(1.0),
        tx.clone(),
    )
    .and_then(|c| {
        c.allow_query_token(conf.allow_query_token.unwrap_or(false))
            .limits(s.proxy_limits)
    })
}

/// The `allow_query_token` warning, when it applies.
pub(crate) fn query_token_warning(s: &Settings) -> Option<&'static str> {
    s.toml_conf.allow_query_token.unwrap_or(false).then_some(
        "saltnitor: security: allow_query_token=true — ?token= is accepted on GET /v1/ensure/stream only; the value is redacted in logs",
    )
}

/// Headless Control API (Saltcode native-router bridge). Sits in front of llama.cpp's native
/// router (--models-preset). Provides the VRAM oracle + /v1/ensure that the router itself lacks.
/// Binds 127.0.0.1 only.
fn spawn_control_api(
    s: &Settings,
    app: &mut App,
    tx: &mpsc::Sender<Event>,
) -> Result<(), BoxError> {
    let controller = Arc::new(control_api(s, tx)?);
    if let Some(warning) = query_token_warning(s) {
        eprintln!("{warning}");
        app.add_log(warning.to_string());
    }
    let control_port = s.toml_conf.control_port.unwrap_or(8765);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], control_port));
    tokio::spawn(async move {
        control_api::serve(controller, addr).await;
    });
    Ok(())
}

/// Start the Event producers (background tasks).
fn spawn_producers(s: &Settings, app: &App, tx: &mpsc::Sender<Event>) {
    // Task A: Keyboard Input Stream
    tui::input::spawn_key_poller(tx.clone());

    // Task B: Hardware Poller (CPU, RAM, VRAM)
    telemetry::hw_poller::spawn_hw_poller(tx.clone(), app.has_nvidia);

    // Task C: Journalctl Log Streamer
    service::journal::spawn_journal_follower(tx.clone(), s.service_name.clone());

    // Task D: Background Model Discovery
    crate::model::discovery::spawn_models_poller(
        tx.clone(),
        s.host.clone(),
        s.port,
        s.toml_conf.infer_bearer.clone(),
    );

    // Task E: Background Session & Port Auditor
    telemetry::port_audit::spawn_port_audit(tx.clone(), s.port);
}
