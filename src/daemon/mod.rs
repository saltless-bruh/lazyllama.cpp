//! The headless daemon (REQ-DMN-001, REQ-DMN-002): owns state, the proxy and the runtime.
//! Clients (TUI, CLI) only talk to it.
pub mod actions;
pub mod admin;
pub mod events;
pub mod lock;
pub mod logging;
pub mod paths;
pub mod server;
pub mod shutdown;
pub mod state;
pub mod tasks;
pub mod token;
pub mod wire;

use crate::cli::{Cli, Exit};
use crate::events::Event;
use crate::runtime;
use crate::startup::{self, HostScan, Settings};
use server::{HostFacts, RuntimeModeName, Shared, hub};
use state::Input;
use std::net::SocketAddr;
use std::sync::Arc;
use tasks::supervise;
use tokio::sync::mpsc;

/// Producer events queued before the hub drains them (same depth as the v0.2 UI channel).
const PRODUCER_QUEUE: usize = 100;

#[derive(Debug, Clone, Copy, Default)]
pub struct DaemonOpts {
    pub allow_root: bool,
}

/// Run the daemon until SIGTERM/SIGINT. Bind failures exit non-zero (REQ-ERR-005/AC2).
pub async fn run(cli: Cli, opts: DaemonOpts) -> Exit {
    logging::init();
    if let Some(msg) = admin::root_refusal(rustix::process::geteuid().as_raw(), opts.allow_root) {
        eprintln!("{msg}");
        return Exit::Error;
    }
    let paths = match paths::RuntimePaths::from_env(&|k| std::env::var(k).ok()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("saltnitor: {e}");
            return Exit::Error;
        }
    };
    let _lock = match take_lock(&paths) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let mut settings = match tokio::task::spawn_blocking(move || {
        let s = startup::load_settings(cli);
        startup::preflight();
        s
    })
    .await
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("saltnitor: start-up failed: {e}");
            return Exit::Error;
        }
    };
    let scan = startup::scan_host().await;
    let (mode, why) = runtime::effective_mode(&settings.toml_conf, &settings.service_name);
    let shared = Shared::new(host_facts(&scan), mode_name(&mode));
    for n in &settings.config_notes {
        shared.log(format!(">>> CONFIG: {n}"));
    }
    shared.log(why);
    if let Some(note) = &scan.gpu_probe_note {
        shared.absorb(Event::Error {
            source: "gpu".into(),
            message: note.clone(),
        });
        shared.log(format!(">>> {note}"));
    }
    let scope = match &mode {
        runtime::Mode::External { unit } => crate::service::systemd::detect_scope(unit).await,
        runtime::Mode::Managed { .. } => crate::service::systemd::Scope::User,
    };
    let rt = match make_runtime(&mode, scope, &mut settings, &shared) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("saltnitor: {e}");
            return Exit::Error;
        }
    };
    let (tx, rx) = mpsc::channel::<Event>(PRODUCER_QUEUE);
    tokio::spawn(hub(shared.clone(), rx));
    let (served, api) = match serve(&paths, &settings, &tx, &shared, &rt).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("saltnitor: {e}");
            return Exit::Error;
        }
    };
    spawn_producers(&settings, &scan, &shared, &tx, &rt);
    shared.apply(Input::Started);
    shared.log(format!(
        "saltnitor: daemon ready on 127.0.0.1:{} and {}",
        control_port(&settings),
        paths.socket.display()
    ));
    if matches!(rt.mode, runtime::Mode::Managed { .. }) {
        let r = rt.clone();
        // ignored: start() logs and records every failure itself
        tokio::spawn(async move {
            let _ = r.start().await;
        });
    }
    if let Some(p) = settings.toml_conf.preload_profile.clone() {
        tokio::spawn(preload(api, p, shared.clone()));
    }
    shutdown::wait_for_signal().await;
    shutdown::drain_and_stop(served, &rt, &shared, &paths).await;
    Exit::Ok
}

/// The runtime dir and the single-instance lock (REQ-DMN-008), before anything binds.
fn take_lock(paths: &paths::RuntimePaths) -> Result<lock::LockGuard, Exit> {
    if let Err(e) = paths.ensure_dir() {
        eprintln!("saltnitor: cannot create {}: {e}", paths.dir.display());
        return Err(Exit::Error);
    }
    match lock::acquire(&paths.lock) {
        Ok(l) => Ok(l),
        Err(lock::LockError::Held { pid }) => {
            eprintln!(
                "saltnitor: daemon already running (pid {}, socket {})",
                pid.map_or("unknown".into(), |p| p.to_string()),
                paths.socket.display()
            );
            Err(Exit::Error)
        }
        Err(lock::LockError::Io(e)) => {
            eprintln!("saltnitor: cannot lock {}: {e}", paths.lock.display());
            Err(Exit::Error)
        }
    }
}

/// Load `profile` at startup through the same path as a request (REQ-DMN-012/AC1), once the
/// runtime is healthy; status says what happened (AC2).
async fn preload(api: Arc<crate::proxy::ControlApi>, profile: String, shared: Arc<Shared>) {
    let period = std::time::Duration::from_millis(crate::config::HEALTH_PROBE_MS);
    let end = tokio::time::Instant::now()
        + std::time::Duration::from_millis(crate::config::MODEL_LOAD_MS);
    while shared.mode == RuntimeModeName::Managed
        && shared
            .runtime_health
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_deref()
            != Some("healthy")
        && tokio::time::Instant::now() < end
    {
        tokio::time::sleep(period).await;
    }
    let req = crate::proxy::EnsureRequest {
        profile: profile.clone(),
        force: None,
    };
    let outcome = api.ensure(req, &crate::proxy::ProgressSink::None).await;
    let failure = match outcome {
        crate::proxy::EnsureOutcome::Loaded { .. } => None,
        crate::proxy::EnsureOutcome::AlreadyResident { .. } => {
            shared.absorb(Event::ActiveModelSet(profile.clone()));
            None
        }
        crate::proxy::EnsureOutcome::Oom(_) => {
            Some("ORACLE_REJECTED: the oracle predicts it does not fit".to_string())
        }
        crate::proxy::EnsureOutcome::Bad(e) | crate::proxy::EnsureOutcome::Err(e) => Some(e),
    };
    shared.set_residency(failure.map_or(Ok(()), Err));
}

fn control_port(s: &Settings) -> u16 {
    s.toml_conf.control_port.unwrap_or(8765)
}

fn mode_name(m: &runtime::Mode) -> RuntimeModeName {
    match m {
        runtime::Mode::Managed { .. } => RuntimeModeName::Managed,
        runtime::Mode::External { .. } => RuntimeModeName::External,
    }
}

/// Managed: a random per-start upstream key held only in memory (REQ-SEC-009/AC2), which the
/// proxy then uses instead of `infer_bearer`, and the runtime on loopback.
fn make_runtime(
    mode: &runtime::Mode,
    scope: crate::service::systemd::Scope,
    settings: &mut Settings,
    shared: &Arc<Shared>,
) -> Result<Arc<runtime::Runtime>, String> {
    let binary = match mode {
        runtime::Mode::External { unit } => {
            return Ok(runtime::Runtime::external(
                unit.clone(),
                scope,
                shared.clone(),
            ));
        }
        runtime::Mode::Managed { binary } => binary.clone(),
    };
    let api_key = token::random_hex().map_err(|e| format!("cannot make the upstream key: {e}"))?;
    let c = &mut settings.toml_conf;
    c.infer_bearer = Some(api_key.clone());
    if c.router_base.is_none() {
        c.router_base = Some(format!("http://127.0.0.1:{}", settings.port));
    }
    let cfg = runtime::ManagedCfg {
        binary,
        router_ini: c.router_ini.clone(),
        port: settings.port,
        api_key,
        term_grace_ms: c.process.term_grace_ms,
    };
    runtime::Runtime::managed(cfg, shared.clone())
        .map_err(|e| format!("cannot start the runtime-spawner thread: {e}"))
}

/// Bind loopback TCP (`/healthz`, `/v1/*`, `/admin/*`) and the admin socket, then serve both.
async fn serve(
    paths: &paths::RuntimePaths,
    settings: &Settings,
    tx: &mpsc::Sender<Event>,
    shared: &Arc<Shared>,
    rt: &Arc<runtime::Runtime>,
) -> Result<(shutdown::Served, Arc<crate::proxy::ControlApi>), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], control_port(settings)));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot bind {addr}: {e} (LISTENER_BIND_FAILED)"))?;
    let (app, uds, api) = admin_side(paths, settings, tx, shared, rt)?;
    tracing::debug!(%addr, socket = %paths.socket.display(), "listeners bound");
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let (done_tx, done) = mpsc::channel(2);
    let tcp_app = app.clone();
    let (rx1, d1) = (stop_rx.clone(), done_tx.clone());
    let proxy = tokio::spawn(async move {
        // ignored: serve returns when drained or when the listener fails; the watcher reports the latter
        let _ = axum::serve(
            listener,
            tcp_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown::stopped(rx1))
        .await;
        let _ = d1.send(()).await;
    });
    tasks::watch_once(shared.tasks.clone(), "proxy", tx.clone(), proxy);
    let socket = tokio::spawn(async move {
        // ignored: as above
        let _ = axum::serve(
            uds,
            app.into_make_service_with_connect_info::<crate::proxy::auth::UdsPeer>(),
        )
        .with_graceful_shutdown(shutdown::stopped(stop_rx))
        .await;
        let _ = done_tx.send(()).await;
    });
    tasks::watch_once(shared.tasks.clone(), "admin_socket", tx.clone(), socket);
    let served = shutdown::Served {
        stop,
        done,
        servers: 2,
    };
    Ok((served, api))
}

fn host_facts(scan: &HostScan) -> HostFacts {
    HostFacts {
        cpu_name: scan.info.cpu_name.clone(),
        cpu_cores: scan.info.cpu_cores,
        ram_total_gb: scan.info.ram_total_gb,
        gpu_name: scan.gpu_name.clone(),
        vram_total_gb: scan.vram_total,
        has_nvidia: scan.has_nvidia,
    }
}

/// The runtime dir, the admin token, the socket and the full app (proxy + admin routes).
fn admin_side(
    paths: &paths::RuntimePaths,
    settings: &Settings,
    tx: &mpsc::Sender<Event>,
    shared: &Arc<Shared>,
    rt: &Arc<runtime::Runtime>,
) -> Result<
    (
        axum::Router,
        admin::PeerCheckedUds,
        Arc<crate::proxy::ControlApi>,
    ),
    String,
> {
    let fail = |what: &str, e: std::io::Error| format!("{what}: {e}");
    let token = token::AdminToken::generate_and_write(&paths.token)
        .map_err(|e| fail(&format!("cannot write {}", paths.token.display()), e))?;
    let uds = admin::bind_socket(&paths.socket)
        .map_err(|e| fail(&format!("cannot bind {}", paths.socket.display()), e))?;
    let uid = rustix::process::getuid().as_raw();
    let mut api = startup::control_api(settings, tx)?.status_source(shared.clone());
    if let Some(rx) = rt.ready_rx() {
        api = api.upstream_ready(rx);
    }
    if let Some(w) = startup::query_token_warning(settings) {
        shared.log(w.to_string());
    }
    let ctx = Arc::new(admin_ctx(settings, shared, rt, tx));
    let api = Arc::new(api);
    let app =
        crate::proxy::app_with_admin(api.clone(), admin::routes(ctx), token.secret().to_string())?;
    Ok((app, admin::PeerCheckedUds::new(uds, uid), api))
}

fn admin_ctx(
    s: &Settings,
    shared: &Arc<Shared>,
    rt: &Arc<runtime::Runtime>,
    tx: &mpsc::Sender<Event>,
) -> admin::AdminCtx {
    let c = &s.toml_conf;
    let managed = matches!(rt.mode, runtime::Mode::Managed { .. });
    admin::AdminCtx {
        shared: shared.clone(),
        runtime: Some(rt.clone()),
        events_tx: tx.clone(),
        upstream: actions::Upstream {
            host: if managed {
                "127.0.0.1".into()
            } else {
                s.host.clone()
            },
            port: s.port,
            infer_bearer: c.infer_bearer.clone(),
            managed,
            service_name: s.service_name.clone(),
            router_ini: c.router_ini.clone(),
        },
        settings: admin::ClientSettings {
            host: s.host.clone(),
            port: s.port,
            service_name: s.service_name.clone(),
            default_ngl: s.ngl,
            default_ctx: s.ctx,
            router_ini: c.router_ini.clone(),
            term_grace_ms: c.process.term_grace_ms,
            control_port: c.control_port.unwrap_or(8765),
        },
        profiles: c
            .profiles
            .iter()
            .map(|(id, p)| admin::ProfileInfo {
                id: id.clone(),
                model: p.model.clone(),
                offload: p.offload,
                est_vram_gb: p.est_vram_gb,
                est_ram_gb: p.est_ram_gb,
            })
            .collect(),
    }
}

fn spawn_producers(
    s: &Settings,
    scan: &HostScan,
    shared: &Arc<Shared>,
    tx: &mpsc::Sender<Event>,
    rt: &Arc<runtime::Runtime>,
) {
    let reg = shared.tasks.clone();
    let (t, nv) = (tx.clone(), scan.has_nvidia);
    supervise(reg.clone(), "hw_poller", true, tx.clone(), move || {
        crate::telemetry::hw_poller::spawn_hw_poller(t.clone(), nv)
    });
    let (t, host, port) = (tx.clone(), s.host.clone(), s.port);
    let key = s.toml_conf.infer_bearer.clone();
    supervise(reg.clone(), "models_poller", true, tx.clone(), move || {
        crate::model::discovery::spawn_models_poller(t.clone(), host.clone(), port, key.clone())
    });
    let t = tx.clone();
    supervise(reg.clone(), "port_audit", true, tx.clone(), move || {
        crate::telemetry::port_audit::spawn_port_audit(t.clone(), port)
    });
    // External mode only: managed mode captures the runtime's own output (REQ-DMN-011).
    let runtime::Mode::External { unit } = &rt.mode else {
        return;
    };
    let (t, unit, scope) = (tx.clone(), unit.clone(), rt.scope);
    supervise(reg, "journal", true, tx.clone(), move || {
        crate::service::journal::spawn_journal_follower(t.clone(), unit.clone(), scope)
    });
}
