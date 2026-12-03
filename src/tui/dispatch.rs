//! The only TUI file that causes side effects: each `Action` becomes the log line and the
//! spawned task the key handler in `main.rs` used to start (v0.2.0).
use super::action::{Action, ServiceVerb};
use super::state::App;
use crate::events::Event;
use crate::{hotswap, interrogate, process, service};
use std::time::Duration;
use tokio::sync::mpsc;

/// What the moved key handlers captured from `main`'s locals: the event sender. Everything else
/// they used (router host/port, bearers, `router_ini`, service name, control port) is read from
/// `App`, as before.
pub struct DispatchCtx {
    pub tx: mpsc::Sender<Event>,
}

pub fn dispatch(action: Action, app: &mut App, ctx: &DispatchCtx) {
    let tx = &ctx.tx;
    match action {
        Action::Terminate(info) => start_terminate(app, &info, tx),
        Action::ConfirmKill(target) => confirm_kill(app, target, tx),
        Action::ApplyTuner { section, kv } => apply_tuner(app, section, kv, tx),
        Action::HotSwap(model) => hot_swap(app, model, tx),
        Action::Interrogate(payload) => interrogate_now(app, payload, tx),
        Action::Service(verb) => service_verb(app, verb, tx),
        Action::KillSwitch => kill_switch(app, tx),
        Action::CrashDump => crash_dump(app, tx),
    }
}

// --- Process control (REQ-PROC-003, REQ-TUI-010): exact PIDs, results come back as log lines ---

/// SIGTERM the selected PID on a blocking thread; the outcome arrives as a `LogLine`.
fn start_terminate(app: &mut App, info: &process::ProcessInfo, tx: &mpsc::Sender<Event>) {
    let target = process::Target::select(info);
    let (svc, grace_ms) = (app.service_name.clone(), app.term_grace_ms);
    let tx = tx.clone();
    app.add_log(format!(
        ">>> PROCESS: SIGTERM {} ({}) requested",
        info.pid, info.name
    ));
    tokio::task::spawn_blocking(move || {
        let guard = process::Guard::current(process::runtime_tree(&svc));
        let result = process::terminate_guarded(&target, &guard, Duration::from_millis(grace_ms));
        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = tx.blocking_send(Event::LogLine(process::describe_terminate(
            &target, &result, grace_ms,
        )));
    });
}

/// The operator pressed `y`: SIGKILL the pinned target on a blocking thread.
fn confirm_kill(app: &mut App, target: process::Target, tx: &mpsc::Sender<Event>) {
    let svc = app.service_name.clone();
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        let guard = process::Guard::current(process::runtime_tree(&svc));
        let result = process::kill_guarded(&target, &guard);
        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = tx.blocking_send(Event::LogLine(process::describe_kill(&target, &result)));
    });
}

fn apply_tuner(
    app: &mut App,
    section: String,
    kv: Vec<(String, String)>,
    tx: &mpsc::Sender<Event>,
) {
    app.add_log(format!(
        ">>> TUNER: writing {} keys to [{}] in router.ini...",
        kv.len(),
        section
    ));
    let svc_name = app.service_name.clone();
    let router_ini = app.router_ini.clone().unwrap_or_default();
    let tx_t = tx.clone();
    tokio::spawn(service::tuner_apply::apply(
        std::path::PathBuf::from(router_ini),
        section,
        kv,
        svc_name,
        tx_t,
    ));
}

fn hot_swap(app: &mut App, chosen_model: String, tx: &mpsc::Sender<Event>) {
    // Native-router hot-swap: warm-load the chosen model BY NAME.
    // The router (--models-preset --models-max 1) autoloads it and
    // evicts the incumbent. No router.env, no systemctl, no sudo.
    app.add_log(format!(
        ">>> HOT-SWAP: Requesting [{}] from router...",
        chosen_model
    ));
    // The direct hop to the raw router uses the router's own key
    // (`infer_bearer`), never the daemon client key, and only for a
    // loopback router (INV-06, REQ-SEC-012/AC1).
    let host_api = app.host.clone();
    let port_api = app.port;
    let warmup_model = chosen_model;
    let bearer = hotswap::direct_router_bearer(&app.host, app.api_key, app.infer_bearer.as_deref());
    let tx_warmup = tx.clone();
    tokio::spawn(async move {
        match hotswap::warm_load(&host_api, port_api, bearer, &warmup_model).await {
            Ok(()) => {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_warmup
                    .send(Event::ActiveModelSet(warmup_model.clone()))
                    .await;
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_warmup
                    .send(Event::LogLine(format!(
                        ">>> HOT-SWAP: [{}] resident & warm.",
                        warmup_model
                    )))
                    .await;
            }
            Err(reason) => {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_warmup
                    .send(Event::Error {
                        source: "hot-swap".into(),
                        message: reason,
                    })
                    .await;
            }
        }
    });
}

fn interrogate_now(app: &mut App, payload: String, tx: &mpsc::Sender<Event>) {
    let tx_api = tx.clone();
    // The interrogator goes through Saltnitor's own endpoint with the client key (REQ-TUI-007/AC1).
    let control_port = app.control_port;
    let bearer = app.client_bearer.clone();
    tokio::spawn(interrogate::strike(control_port, bearer, payload, tx_api));
}

fn service_verb(app: &mut App, verb: ServiceVerb, tx: &mpsc::Sender<Event>) {
    let svc = app.service_name.clone();
    let tx_s = tx.clone();
    match verb {
        ServiceVerb::Start => {
            app.add_log(format!(">>> SYSTEMCTL: Starting {}...", svc));
            tokio::spawn(async move {
                service::systemd::run_and_report(
                    "sudo",
                    "start",
                    &svc,
                    &tx_s,
                    &format!(">>> SYSTEMCTL: {svc} started."),
                )
                .await;
            });
        }
        ServiceVerb::Stop => {
            app.add_log(format!(">>> SYSTEMCTL: Stopping {}...", svc));
            tokio::spawn(async move {
                service::systemd::run_and_report(
                    "sudo",
                    "stop",
                    &svc,
                    &tx_s,
                    &format!(">>> SYSTEMCTL: {svc} stopped."),
                )
                .await;
            });
        }
        ServiceVerb::Restart => {
            app.add_log(format!(">>> SYSTEMCTL: Restarting {}...", svc));
            tokio::spawn(async move {
                service::systemd::run_and_report(
                    "sudo",
                    "restart",
                    &svc,
                    &tx_s,
                    &format!(">>> SYSTEMCTL: {svc} restarted."),
                )
                .await;
            });
        }
    }
}

fn kill_switch(app: &mut App, tx: &mpsc::Sender<Event>) {
    // Kill-switch must STOP the unit. With Restart=always a bare SIGKILL is
    // respawned in ~2s and VRAM never frees; stopping the unit wins and stays down.
    let svc = app.service_name.clone();
    app.add_log(">>> TACTICAL KILL-SWITCH: stopping unit (frees VRAM, stays down)...".to_string());
    let tx_k = tx.clone();
    tokio::spawn(async move {
        service::systemd::run_and_report(
            "sudo",
            "stop",
            &svc,
            &tx_k,
            ">>> KILL-SWITCH: unit stopped, VRAM freed. (Shift+S to restart.)",
        )
        .await;
    });
}

fn crash_dump(app: &mut App, tx: &mpsc::Sender<Event>) {
    // Crash dump -> an ABSOLUTE path under $HOME, and report where it went (or
    // if it failed) instead of writing to an unknown CWD and swallowing errors.
    let timestamp = jiff::ZonedDateTime::now()
        .strftime("%Y%m%d_%H%M%S")
        .to_string();
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let path = format!("{}/saltnitor_crash_{}.txt", home, timestamp);
    let content = app.crash_dump_text(&timestamp);
    app.add_log(format!(">>> CRASH DUMP -> {}", path));
    let tx_d = tx.clone();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        match tokio::fs::File::create(&path).await {
            Ok(mut file) => {
                if file.write_all(content.as_bytes()).await.is_ok() {
                    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                    let _ = tx_d
                        .send(Event::LogLine(format!(">>> CRASH DUMP: saved to {}", path)))
                        .await;
                } else {
                    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                    let _ = tx_d
                        .send(Event::LogLine(format!(
                            ">>> CRASH DUMP ERROR: write failed -> {}",
                            path
                        )))
                        .await;
                }
            }
            Err(e) => {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_d
                    .send(Event::LogLine(format!(
                        ">>> CRASH DUMP ERROR: cannot create {} ({})",
                        path, e
                    )))
                    .await;
            }
        }
    });
}
