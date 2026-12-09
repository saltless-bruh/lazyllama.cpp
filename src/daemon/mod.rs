//! The headless daemon (REQ-DMN-001, REQ-DMN-002): owns state, the proxy and the runtime.
//! Clients (TUI, CLI) only talk to it.
pub mod server;
pub mod state;
pub mod tasks;
pub mod wire;

use crate::cli::{Cli, Exit};
use crate::events::Event;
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
pub async fn run(cli: Cli, _opts: DaemonOpts) -> Exit {
    let settings = match tokio::task::spawn_blocking(move || {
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
    let shared = Shared::new(host_facts(&scan), RuntimeModeName::External);
    for n in &settings.config_notes {
        shared.log(format!(">>> CONFIG: {n}"));
    }
    let (tx, rx) = mpsc::channel::<Event>(PRODUCER_QUEUE);
    tokio::spawn(hub(shared.clone(), rx));

    let control_port = settings.toml_conf.control_port.unwrap_or(8765);
    let addr = SocketAddr::from(([127, 0, 0, 1], control_port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("saltnitor: cannot bind {addr}: {e} (LISTENER_BIND_FAILED)");
            return Exit::Error;
        }
    };
    let app = match proxy_app(&settings, &tx, &shared) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("saltnitor: {e}");
            return Exit::Error;
        }
    };
    let proxy = tokio::spawn(async move {
        // ignored: serve returns only when the listener fails; the watcher below reports that
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    tasks::watch_once(shared.tasks.clone(), "proxy", tx.clone(), proxy);
    spawn_producers(&settings, &scan, &shared, &tx);
    shared.apply(Input::Started);
    shared.log(format!("saltnitor: daemon ready on {addr}"));
    wait_for_stop_signal().await;
    shared.log("saltnitor: daemon stopping".to_string());
    Exit::Ok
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

fn proxy_app(
    settings: &Settings,
    tx: &mpsc::Sender<Event>,
    shared: &Arc<Shared>,
) -> Result<axum::Router, String> {
    let api = startup::control_api(settings, tx)?.status_source(shared.clone());
    if let Some(w) = startup::query_token_warning(settings) {
        shared.log(w.to_string());
    }
    crate::proxy::app(Arc::new(api))
}

fn spawn_producers(s: &Settings, scan: &HostScan, shared: &Arc<Shared>, tx: &mpsc::Sender<Event>) {
    let reg = shared.tasks.clone();
    let (t, nv) = (tx.clone(), scan.has_nvidia);
    supervise(reg.clone(), "hw_poller", true, tx.clone(), move || {
        crate::telemetry::hw_poller::spawn_hw_poller(t.clone(), nv)
    });
    let (t, host, port) = (tx.clone(), s.host.clone(), s.port);
    supervise(reg.clone(), "models_poller", true, tx.clone(), move || {
        crate::model::discovery::spawn_models_poller(t.clone(), host.clone(), port)
    });
    let t = tx.clone();
    supervise(reg.clone(), "port_audit", true, tx.clone(), move || {
        crate::telemetry::port_audit::spawn_port_audit(t.clone(), port)
    });
    let (t, unit) = (tx.clone(), s.service_name.clone());
    supervise(reg, "journal", true, tx.clone(), move || {
        crate::service::journal::spawn_journal_follower(t.clone(), unit.clone())
    });
}

async fn wait_for_stop_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(mut term), Ok(mut int)) => {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        _ => std::future::pending::<()>().await,
    }
}
