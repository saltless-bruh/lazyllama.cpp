//! The only TUI file that causes side effects. Every `Action` is one call to the daemon's
//! admin API (REQ-ARCH-005/AC1, REQ-TUI-001); the daemon does the work and reports it on the
//! event stream as the log lines the operator saw in v0.2. Only the interrogator talks to the
//! inference endpoint, as a client, with the client key (REQ-TUI-007/AC1).
use super::action::{Action, ServiceVerb};
use super::bridge::ClientSlot;
use super::state::App;
use crate::daemon::actions::{CrashDump, HotSwap, ProcessRef, TunerApply};
use crate::events::Event;
use crate::interrogate;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub struct DispatchCtx {
    pub tx: mpsc::Sender<Event>,
    /// The attached daemon client; `None` while offline.
    pub client: ClientSlot,
}

pub fn dispatch(action: Action, app: &mut App, ctx: &DispatchCtx) {
    match action {
        Action::Terminate(info) => {
            let r = ProcessRef {
                name: info.name.clone(),
                start_time_ticks: info.start_time_ticks,
                uid: info.uid,
            };
            post(ctx, format!("/admin/processes/{}/term", info.pid), json!(r));
        }
        Action::ConfirmKill(t) => {
            let r = ProcessRef {
                name: t.name.clone(),
                start_time_ticks: t.identity.start_time_ticks,
                uid: t.identity.uid,
            };
            post(ctx, format!("/admin/processes/{}/kill", t.pid), json!(r));
        }
        Action::ApplyTuner { section, kv } => {
            post(
                ctx,
                "/admin/tuner/apply".into(),
                json!(TunerApply { section, kv }),
            );
        }
        Action::HotSwap(model) => {
            let body = HotSwap {
                model,
                use_key: app.api_key,
            };
            post(ctx, "/admin/hotswap".into(), json!(body));
        }
        Action::Interrogate(payload) => {
            let bearer = app.client_bearer.clone();
            tokio::spawn(interrogate::strike(
                app.control_port,
                bearer,
                payload,
                ctx.tx.clone(),
            ));
        }
        Action::Service(verb) => {
            let v = match verb {
                ServiceVerb::Start => "start",
                ServiceVerb::Stop => "stop",
                ServiceVerb::Restart => "restart",
            };
            app.add_log(format!(">>> RUNTIME: {v} requested"));
            post(ctx, format!("/admin/runtime/{v}"), Value::Null);
        }
        Action::KillSwitch => {
            app.add_log(">>> TACTICAL KILL-SWITCH: emergency stop requested".to_string());
            post(ctx, "/admin/runtime/emergency-stop".into(), Value::Null);
        }
        Action::AskRequests(prompt) => ask_requests(ctx, prompt),
        Action::CrashDump => {
            let timestamp = jiff::ZonedDateTime::now()
                .strftime("%Y%m%d_%H%M%S")
                .to_string();
            let content = app.crash_dump_text(&timestamp);
            post(
                ctx,
                "/admin/crash-dump".into(),
                json!(CrashDump { timestamp, content }),
            );
        }
    }
}

/// Fetch the request counts for a confirmation prompt; they come back as an event. On failure
/// the prompt keeps `n/a` and the error is logged.
fn ask_requests(ctx: &DispatchCtx, prompt: u64) {
    let client = ctx.client.read().ok().and_then(|c| c.clone());
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        let result = match client {
            Some(c) => c
                .get("/admin/requests")
                .await
                .map_err(|e| e.to_string())
                .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string())),
            None => Err("OFFLINE: not asked".to_string()),
        };
        let counts = match result {
            Ok(counts) => Some(counts),
            Err(message) => {
                let error = Event::Error {
                    source: "daemon".into(),
                    message: format!("/admin/requests: {message}"),
                };
                // ignored: the send below finds the same closed channel
                let _ = tx.send(error).await;
                None
            }
        };
        let event = Event::Requests { prompt, counts };
        // ignored: send fails only when the UI is gone, so there is no one left to tell
        let _ = tx.send(event).await;
    });
}

/// Send one admin call on a task; a failure (or being offline) comes back as an error line.
fn post(ctx: &DispatchCtx, path: String, body: Value) {
    let client = ctx.client.read().ok().and_then(|c| c.clone());
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        let result = match client {
            Some(c) => c
                .post(&path, &body)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => Err("OFFLINE: not sent".to_string()),
        };
        if let Err(message) = result {
            // ignored: send fails only when the UI is gone, so there is no one left to tell
            let _ = tx
                .send(Event::Error {
                    source: "daemon".into(),
                    message: format!("{path}: {message}"),
                })
                .await;
        }
    });
}
