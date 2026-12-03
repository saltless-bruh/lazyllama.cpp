use app::App;
use clap::Parser;
use crossterm::{
    ExecutableCommand,
    event::{self, Event as CEvent},
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use events::Event;
use ratatui::{Terminal, backend::CrosstermBackend};
use saltnitor::telemetry::{
    self,
    nvidia_smi::{GpuProbe, NVIDIA_SMI, probe_device},
    system::{HostInfo, host_info},
};
use saltnitor::{
    app, auth, config, control_api, events, interrogate, proxy_stream, service, tui, ui,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::{io, time::Duration};
use sysinfo::{CpuRefreshKind, System};
use tokio::sync::mpsc;

/// Saltnitor: High-performance hybrid hardware monitor and LLM orchestrator.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[arg(short, long)]
    port: Option<u16>, // Changed to Option so we know if the user explicitly typed it

    #[arg(long)]
    host: Option<String>,

    #[arg(short, long)]
    service_name: Option<String>,

    /// Config file to load (default: $XDG_CONFIG_HOME/saltnitor/config.toml, then ~/.config/...).
    #[arg(long, value_name = "FILE")]
    config: Option<std::path::PathBuf>,
}

/// Oracle metadata per profile, in the shape `control_api` consumes.
fn profile_metas(cfg: &config::ConfigV1) -> HashMap<String, control_api::ProfileMeta> {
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 0. Parse Command Line Arguments
    let cli = Cli::parse();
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
    let final_port = cli.port.or(toml_conf.port).unwrap_or(8080);
    let final_host = cli
        .host
        .or(toml_conf.host.clone())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let final_svc = cli
        .service_name
        .or(toml_conf.service_name.clone())
        .unwrap_or_else(|| "llama-router".to_string());
    let final_ngl = toml_conf.default_ngl.unwrap_or(33);
    let final_ctx = toml_conf.default_ctx.unwrap_or(8192);

    // --- Enforce Pre-Flight Checks ---
    if let Err(e) = service::preflight::check_dependencies() {
        eprintln!("\n[!] SALTNITOR BOOT SEQUENCE HALTED");
        eprintln!("[!] {}", e);
        eprintln!(
            "[!] Please install the required packages (e.g., 'iproute2', 'psmisc', 'systemd') and try again.\n"
        );
        std::process::exit(1);
    }

    // 2. Pre-Flight Hardware Scan
    let mut sys = System::new_all();
    sys.refresh_cpu_specifics(CpuRefreshKind::everything());
    sys.refresh_memory();

    // Get Dynamic CPU & RAM
    let HostInfo {
        cpu_name,
        cpu_cores: cpu_core_count,
        ram_total_gb: ram_total,
    } = host_info(&sys);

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

    // 3. Terminal Initialization
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // 4. Application State & Channels
    let mut app = App::new(
        cpu_name,
        cpu_core_count,
        ram_total,
        gpu_name,
        vram_total,
        has_nvidia,
        final_host.clone(),
        final_port,
        final_svc.clone(),
        final_ngl,
        final_ctx,
    );
    app.router_ini = toml_conf.router_ini.clone();
    app.term_grace_ms = toml_conf.process.term_grace_ms;
    app.control_port = toml_conf.control_port.unwrap_or(8765);
    app.client_bearer = config::client_bearer(toml_conf.client_key_env.as_deref());
    app.infer_bearer = toml_conf.infer_bearer.clone();
    app.redactor = auth::Redactor::new(
        [
            control_token.clone(),
            toml_conf.infer_bearer.clone(),
            app.client_bearer.clone(),
        ]
        .into_iter()
        .flatten()
        .collect(),
    );
    for n in &config_notes {
        app.add_log(format!(">>> CONFIG: {n}"));
    }
    if let Some(note) = &gpu_probe_note {
        app.add_log(format!(">>> {note}"));
        app.last_error = Some(format!("gpu: {note}"));
    }
    let (tx, mut rx) = mpsc::channel::<Event>(100);
    let ctx = tui::dispatch::DispatchCtx { tx: tx.clone() };

    // --- Headless Control API (Saltcode native-router bridge) ---
    // Sits in front of llama.cpp's native router (--models-preset). Provides the
    // VRAM oracle + /v1/ensure that the router itself lacks. Binds 127.0.0.1 only.
    {
        let controller = Arc::new(
            control_api::ControlApi::new(
                profile_metas(&toml_conf),
                toml_conf
                    .router_base
                    .clone()
                    .unwrap_or_else(|| format!("http://{}:{}", final_host, final_port)),
                toml_conf.infer_bearer.clone(),
                control_token.clone(),
                toml_conf.reserve_vram_gb.unwrap_or(0.8),
                toml_conf.reserve_ram_gb.unwrap_or(1.0),
                tx.clone(),
            )
            .and_then(|c| {
                c.allow_query_token(toml_conf.allow_query_token.unwrap_or(false))
                    .limits(proxy_limits)
            })?,
        );
        if toml_conf.allow_query_token.unwrap_or(false) {
            let warning = "saltnitor: security: allow_query_token=true — ?token= is accepted on GET /v1/ensure/stream only; the value is redacted in logs";
            eprintln!("{warning}");
            app.add_log(warning.to_string());
        }
        let control_port = toml_conf.control_port.unwrap_or(8765);
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], control_port));
        tokio::spawn(async move {
            control_api::serve(controller, addr).await;
        });
    }

    // 5. Start Event Producers (Background Tasks)
    let tx_keys = tx.clone();
    let tx_logs = tx.clone();

    // Task A: Keyboard Input Stream
    tokio::spawn(async move {
        loop {
            match event::poll(Duration::from_millis(250)) {
                Ok(true) => match event::read() {
                    Ok(CEvent::Key(key)) => {
                        if tx_keys.send(Event::Key(key)).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = tx_keys
                            .send(Event::Error {
                                source: "keys".into(),
                                message: format!("terminal read failed: {e}"),
                            })
                            .await;
                        break;
                    }
                },
                Ok(false) => {}
                Err(e) => {
                    let _ = tx_keys
                        .send(Event::Error {
                            source: "keys".into(),
                            message: format!("terminal poll failed: {e}"),
                        })
                        .await;
                    break;
                }
            }
        }
    });

    // Task B: Hardware Poller (CPU, RAM, VRAM)
    telemetry::hw_poller::spawn_hw_poller(tx.clone(), app.has_nvidia);

    // Task C: Journalctl Log Streamer
    service::journal::spawn_journal_follower(tx_logs, final_svc.clone());

    // Task D: Background Model Discovery
    let tx_models = tx.clone();
    let host_d = final_host.clone();
    let port_d = final_port;
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        loop {
            // Ping the router's model manifest endpoint dynamically
            let url = format!("http://{}:{}/v1/models", host_d, port_d);
            if let Ok(res) = client.get(&url).send().await
                && let Ok(json) = res.json::<serde_json::Value>().await
                && let Some(data) = json.get("data").and_then(|d| d.as_array())
            {
                let models: Vec<String> = data
                    .iter()
                    .filter_map(|m| {
                        m.get("id")
                            .and_then(|id| id.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect();

                let _ = tx_models.send(Event::ModelsFetched(models)).await;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Task E: Background Session & Port Auditor
    telemetry::port_audit::spawn_port_audit(tx.clone(), final_port);

    // 5. The Render & Control Loop
    loop {
        terminal.draw(|f| ui::draw(f, &mut app))?;

        tokio::select! {
            Some(event) = rx.recv() => {
                match event {
                    Event::Key(key) => {
                        if let Some(a) = tui::keys::route_key(&mut app, &key) {
                            tui::dispatch::dispatch(a, &mut app, &ctx);
                        }
                    }
                    // --- Live Streaming Event Handlers ---
                    Event::ApiStreamStart { ttft_ms } => {
                        app.last_ttft = ttft_ms;
                        app.last_api_result.clear(); // Clear the "Sending payload..." message
                    }
                    Event::ApiStreamChunk(token) => {
                        app.last_api_result.push_str(&token); // Paint it to the screen instantly
                    }
                    Event::ApiStreamEnd { metrics, status } => {
                        let (ttft, pp, tg) = interrogate::render(&metrics);
                        app.last_metrics = metrics;
                        let final_msg = format!("[{}] {}", status, app.last_api_result.chars().take(30).collect::<String>());
                        app.add_log(format!("API Strike: {ttft} | {pp} | {tg} | {final_msg}"));
                    }
                    Event::ModelsFetched(models) => {
                        app.available_models = models;

                        // --- Auto-select the first model if we don't have one ---
                        if app.active_model == "None" && !app.available_models.is_empty() {
                            let first_model = app.available_models[0].clone();
                            app.active_model = first_model.clone();

                            // Dynamically rewrite the console input with the first discovered model
                            app.console_input = format!(r#"{{"model": "{}", "messages": [{{"role": "user", "content": "ping"}}]}}"#, first_model);
                            app.console_cursor = app.console_input.chars().count();
                        }

                        // --- FIXED: Prevent out-of-bounds using the new Hot-Swap ListState ---
                        if let Some(selected) = app.hot_swap_state.selected() {
                            if selected >= app.available_models.len() && !app.available_models.is_empty() {
                                // If the list shrank, snap the cursor to the bottom
                                app.hot_swap_state.select(Some(app.available_models.len() - 1));
                            } else if app.available_models.is_empty() {
                                // If all models were deleted, clear the cursor
                                app.hot_swap_state.select(None);
                            }
                        } else if !app.available_models.is_empty() {
                            // If we just booted and have models, initialize the cursor at index 0
                            app.hot_swap_state.select(Some(0));
                        }
                    }
                    Event::PortAudit(status) => {
                        app.port_status = status;
                    }
                    Event::HardwareUpdate { ram_used, cpu_load, gpu, cpu_cores, swap_used, swap_total, processes, users, sys_uptime } => {
                        app.ram_used = ram_used;
                        app.cpu_cores = cpu_cores;
                        app.swap_used = swap_used;
                        app.swap_total = swap_total;
                        app.sys_uptime = sys_uptime;
                        app.apply_gpu_sample(gpu);

                        app.set_processes(&processes, users);

                        if app.cpu_history.len() >= 100 { app.cpu_history.remove(0); }
                        app.cpu_history.push(cpu_load);
                    }
                    Event::LogLine(line) => {
                        app.add_log(line);
                    }
                    Event::ActiveModelSet(m) => {
                        app.active_model = m.clone();
                        app.add_log(format!(">>> EXTERNAL: resident model is now {}", m));
                    }
                    Event::Error { source, message } => {
                        if source == "interrogator" {
                            // Show why the strike failed in the deck instead of leaving "Sending payload...".
                            if app.last_api_result == "Sending payload..." { app.last_api_result.clear(); }
                            app.last_api_result.push_str(&format!("ERROR: {message}"));
                        }
                        app.last_error = Some(format!("{source}: {message}"));
                        app.add_log(format!(">>> ERROR [{source}]: {message}"));
                    }
                    Event::Tick => {}
                }
            }
        }

        if app.should_quit {
            break;
        }
    }

    // Save the history buffer; a failure is printed after the alternate screen is left (below).
    let history_error = if app.console_history.is_empty() {
        None
    } else {
        let path = interrogate::history_path(&|k| std::env::var(k).ok());
        interrogate::save_history(&path, &app.console_history.join("\n")).err()
    };

    // 6. Clean Teardown
    disable_raw_mode()?;
    io::stdout().execute(LeaveAlternateScreen)?;
    if let Some(e) = history_error {
        eprintln!("saltnitor: {e}");
    }
    Ok(())
}
