//! The only TUI file that causes side effects. Every `Action` is one call to the daemon's
//! admin API (REQ-ARCH-005/AC1, REQ-TUI-001); the daemon does the work and reports it on the
//! event stream as the log lines the operator saw in v0.2. Only the interrogator talks to the
//! inference endpoint, as a client, with the client key (REQ-TUI-007/AC1).
use super::action::{Action, Fetch, ServiceVerb};
use super::bridge::ClientSlot;
use super::state::App;
use crate::daemon::actions::{CrashDump, HotSwap, ProcessRef};
use crate::events::{Event, ViewReply};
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
        Action::ApplyTuner {
            profile, params, ..
        } => {
            let path = format!("/admin/profile/{}/params", encoded(&profile));
            let body = json!({ "params": params });
            ask(ctx, Call::Apply(path, body), move |result| {
                ViewReply::Applied {
                    profile,
                    sent: params,
                    result,
                }
            });
        }
        Action::DeriveBaseline { profile, new_id } => {
            let body = json!({ "profile": profile, "as": new_id });
            let path = "/admin/profile/derive-baseline".into();
            ask(ctx, Call::Post(path, body), ViewReply::Derived);
        }
        Action::Fetch(what) => fetch(ctx, what),
        Action::HotSwap(model) => {
            // the daemon sends the router its key only to a loopback router
            let body = HotSwap {
                model,
                use_key: true,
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
            let path = format!("/admin/runtime/{v}");
            // a restart that was confirmed for a runtime that ran starts no stopped one
            if verb == ServiceVerb::Restart && !app.prompt_stopped {
                post_unless_stopped(ctx, path);
            } else {
                post(ctx, path, Value::Null);
            }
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

/// A profile ID as one URL segment or query value.
fn encoded(id: &str) -> String {
    id.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn fetch(ctx: &DispatchCtx, what: Fetch) {
    match what {
        Fetch::Runtimes => ask(
            ctx,
            Call::Get("/admin/runtimes".into()),
            ViewReply::Runtimes,
        ),
        Fetch::Models => ask(ctx, Call::Get("/admin/models".into()), ViewReply::Models),
        Fetch::Tuner(asked) => {
            let id = asked.as_deref().map(encoded).unwrap_or_default();
            let path = format!("/admin/tuner?profile={id}");
            ask(ctx, Call::Get(path), move |result| ViewReply::Tuner {
                asked,
                result,
            });
        }
    }
}

enum Call {
    Get(String),
    Post(String, Value),
    /// A POST with no time limit: an apply waits for the active streams to end.
    Apply(String, Value),
}

/// Make one call whose answer a screen shows; it comes back as a `View` event.
fn ask(
    ctx: &DispatchCtx,
    call: Call,
    reply: impl FnOnce(Result<Value, String>) -> ViewReply + Send + 'static,
) {
    let client = ctx.client.read().ok().and_then(|c| c.clone());
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        let result = match client {
            Some(c) => match &call {
                Call::Get(path) => c.get(path).await,
                Call::Post(path, body) => c.post(path, body).await,
                Call::Apply(path, body) => c.post_unbounded(path, body).await,
            }
            .map_err(|e| e.to_string()),
            None => Err("OFFLINE: not sent".to_string()),
        };
        // ignored: send fails only when the UI is gone, so there is no one left to tell
        let _ = tx.send(Event::View(Box::new(reply(result)))).await;
    });
}

/// Fetch the request counts for a confirmation prompt; they come back as an event. On failure
/// the prompt keeps `n/a` and the error is logged.
fn ask_requests(ctx: &DispatchCtx, prompt: u64) {
    let client = ctx.client.read().ok().and_then(|c| c.clone());
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        // before the counts: `y` is taken only once they are on screen
        if let Some(c) = &client
            && c.runtime_stopped().await.is_ok_and(|s| s)
        {
            // ignored: send fails only when the UI is gone
            let _ = tx.send(Event::PromptStopped { prompt }).await;
        }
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

/// `post`, but nothing when the runtime is stopped by now: the screen did not show it.
fn post_unless_stopped(ctx: &DispatchCtx, path: String) {
    let client = ctx.client.read().ok().and_then(|c| c.clone());
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        let result = match client {
            Some(c) => match c.runtime_stopped().await {
                Ok(true) => {
                    Err("the runtime was stopped in the meantime; nothing was changed".into())
                }
                Ok(false) => c
                    .post(&path, &Value::Null)
                    .await
                    .map(drop)
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            },
            None => Err("OFFLINE: not sent".to_string()),
        };
        if let Err(message) = result {
            let source = "daemon".into();
            // ignored: send fails only when the UI is gone, so there is no one left to tell
            let _ = tx.send(Event::Error { source, message }).await;
        }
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
