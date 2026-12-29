//! The scratch instance of a validation (REQ-RT-012/AC1): the candidate under its own guard,
//! on a loopback port of its own with its own preset. It is checked (health, model READY, one
//! chat) and always stopped again; an operator stop or a caller that went away ends it.
use super::backend::{Backend, Running, StopError};
use super::env::EffectiveEnv;
use super::health;
use super::instances::Instances;
use super::launch::{LaunchSpec, LineSink};
use super::logs::{LOG_RING_LINES, LogRing};
use super::router::load_via_router;
use super::smoke::{self, Limits};
use crate::proxy::KeyGate;
use crate::proxy::auth::Redactor;
use serde::Serialize;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

/// Lines of the scratch runtime's output that go into the failure of a check.
const FAILURE_TAIL_LINES: usize = 10;

/// Gives the next port to try. A test gives its own; the daemon gives `free_ports`.
pub type Ports = Box<dyn FnMut() -> std::io::Result<u16> + Send + Sync>;

/// Free loopback ports, never one of `avoid` (the upstream and the control port).
pub fn free_ports(avoid: [u16; 2]) -> Ports {
    Box::new(move || {
        loop {
            let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
                .local_addr()?
                .port();
            if !avoid.contains(&port) {
                return Ok(port);
            }
        }
    })
}

/// One check of the scratch run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// Why the run gives no verdict.
#[derive(Debug, thiserror::Error)]
pub enum Interrupted {
    #[error("cancelled: the operator stopped the runtime")]
    Stopped,
    #[error("cancelled: the client went away")]
    Gone,
    /// The scratch runtime did not end: nothing else may be started beside it.
    #[error("the scratch runtime did not stop: {0}")]
    StillRunning(#[from] StopError),
    #[error("the validation failed inside: {0}")]
    Panicked(String),
    #[error("no port for the scratch runtime: {0}")]
    NoPort(String),
}

/// What ends a validation from outside. After it fired once, do not use it again.
pub struct Abort {
    pub stop: watch::Receiver<u64>,
    /// Closes when the client that asked for the validation goes away.
    pub gone: oneshot::Receiver<()>,
}

impl Abort {
    /// Run `work` unless something ends the validation first.
    pub async fn guard<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Interrupted> {
        tokio::select! {
            biased;
            _ = self.stop.changed() => Err(Interrupted::Stopped),
            _ = &mut self.gone => Err(Interrupted::Gone),
            done = work => Ok(done),
        }
    }
}

/// What to start and how to check it.
pub struct Scratch {
    pub backend: Arc<dyn Backend>,
    pub env: EffectiveEnv,
    /// The command line for a port.
    pub argv: Box<dyn Fn(u16) -> Vec<OsString> + Send + Sync>,
    pub router: bool,
    pub model_id: String,
    pub key: String,
    pub limits: Limits,
    /// Every line of the runtime goes through it before it is kept or logged.
    pub redactor: Arc<Redactor>,
}

async fn wait_healthy(http: &reqwest::Client, r: &Running) -> Result<(), String> {
    let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
    let probe = async {
        loop {
            let ok = health::probe(http, r.port()).await.is_ok();
            // asked first: an answer on a port whose runtime ended is another process's
            if let Some(how) = r.exited() {
                return Err(format!("the runtime exited: {how}"));
            }
            if ok {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(crate::config::SCRATCH_HEALTH_POLL_MS)).await;
        }
    };
    tokio::time::timeout(budget, probe)
        .await
        .unwrap_or_else(|_| Err(format!("not healthy within {} ms", budget.as_millis())))
}

fn check(id: &'static str, result: Result<String, String>) -> Check {
    let ok = result.is_ok();
    let detail = result.unwrap_or_else(|e| e);
    Check { id, ok, detail }
}

/// Model READY, then the chat. A check that fails ends the list.
async fn exercise(http: &reqwest::Client, s: &Scratch, r: &Running) -> Vec<Check> {
    let port = r.port();
    let ours = check("smoke:identity", identity(http, &s.model_id, port).await);
    if !ours.ok {
        return vec![ours];
    }
    let ready = if s.router {
        let base = format!("http://127.0.0.1:{port}");
        let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        load_via_router(
            http,
            &base,
            Some(&s.key),
            &s.model_id,
            budget,
            &KeyGate::default().guarded_by(Some(r.pid())),
        )
        .await
        .map(|()| "the router lists the model READY".to_string())
    } else {
        Ok("healthy with its model".to_string())
    };
    let loaded = ready.is_ok();
    let mut out = vec![ours, check("smoke:model_ready", ready)];
    if loaded {
        let chat = smoke::chat(http, port, &s.key, &s.model_id, s.limits).await;
        out.push(check("smoke:chat_stream", chat));
    }
    out
}

/// End the scratch tree and be sure it is gone.
async fn end(i: &Instances, s: &Scratch, r: &Running) -> Result<(), Interrupted> {
    s.backend.stop(r).await?;
    i.hold_scratch(None);
    Ok(())
}

/// A key that is no run's: it is not made from the real one, so it tells a listener that is
/// not the child nothing about it.
const WRONG_KEY: &str = "lazyllama-identity-check-wrong-key";

/// The answering server must be the child: it refuses a key that is not the scratch run's own.
/// A server that takes any key, or another one, does not pass.
async fn identity(http: &reqwest::Client, model_id: &str, port: u16) -> Result<String, String> {
    let body = serde_json::json!({
        "model": model_id,
        "max_tokens": 1,
        "messages": [{ "role": "user", "content": "." }],
    });
    let sent = http
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .bearer_auth(WRONG_KEY)
        .timeout(Duration::from_millis(crate::config::HEALTH_PROBE_MS))
        .json(&body)
        .send()
        .await;
    match sent.map(|r| r.status().as_u16()) {
        Ok(401 | 403) => Ok("the server takes only the scratch run's own key".into()),
        Ok(code) => Err(format!(
            "the server on port {port} answered {code} to a wrong key: it is not known to be \
             the runtime that was started"
        )),
        Err(e) => Err(format!("the key check was not answered: {e}")),
    }
}

/// A check counts only if the child was still there after it.
fn alive(mut c: Check, r: &Running) -> Check {
    if let Some(how) = r.exited()
        && c.ok
    {
        c.ok = false;
        c.detail = format!("the runtime exited: {how}");
    }
    c
}

/// Start the scratch runtime, check it and stop it. A port that another process took between
/// the choice and the bind is tried again, `SCRATCH_PORT_ATTEMPTS` times.
pub async fn run(
    i: &Arc<Instances>,
    s: &Scratch,
    ports: &mut Ports,
    abort: &mut Abort,
) -> Result<Vec<Check>, Interrupted> {
    let ring = Arc::new(LogRing::with_capacity(LOG_RING_LINES));
    let (lines, shared) = (ring.clone(), i.shared.clone());
    let redactor = s.redactor.clone();
    let on_line: LineSink = Arc::new(move |tag, line| {
        let line = redactor.redact(line);
        lines.push(line.clone());
        shared.log(format!("{tag}: {line}"));
    });
    let tail = |why: String| format!("{why}\n{}", ring.tail(FAILURE_TAIL_LINES).join("\n"));
    let mut last = "every chosen port was taken".to_string();
    for _ in 0..crate::config::SCRATCH_PORT_ATTEMPTS {
        let port = ports().map_err(|e| Interrupted::NoPort(e.to_string()))?;
        if health::port_free(port).await.is_err() {
            last = format!("port {port} is taken");
            continue;
        }
        let spec = LaunchSpec {
            argv: (s.argv)(port),
            env: s.env.clone(),
            port,
            log_tag: "validate".into(),
            on_line: on_line.clone(),
        };
        let running = match s.backend.start(&spec).await {
            Ok(r) => r,
            Err(e) => return Ok(vec![check("smoke:health", Err(e.to_string()))]),
        };
        i.hold_scratch(Some(running.clone()));
        let healthy = abort.guard(wait_healthy(&i.http, &running)).await;
        let healthy = match healthy {
            Ok(h) => h,
            Err(why) => {
                end(i, s, &running).await?;
                return Err(why);
            }
        };
        if let Err(why) = healthy {
            let exited = running.exited().is_some();
            end(i, s, &running).await?;
            if exited && health::port_free(port).await.is_err() {
                last = format!("port {port} was taken before the runtime bound it");
                continue;
            }
            return Ok(vec![check("smoke:health", Err(tail(why)))]);
        }
        let mut checks = vec![check("smoke:health", Ok(format!("healthy on port {port}")))];
        let mut checks = vec![alive(checks.remove(0), &running)];
        let rest = abort.guard(exercise(&i.http, s, &running)).await;
        let rest = rest.map(|r| {
            r.into_iter()
                .map(|c| alive(c, &running))
                .collect::<Vec<_>>()
        });
        end(i, s, &running).await?;
        checks.extend(rest?);
        if let Some(failed) = checks.iter_mut().find(|c| !c.ok) {
            failed.detail = tail(std::mem::take(&mut failed.detail));
        }
        return Ok(checks);
    }
    Err(Interrupted::NoPort(last))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use std::sync::{Arc, Mutex};

    /// The wrong-key probe sends a value that is not made from the run's key: `identity` is
    /// not given that key at all.
    #[tokio::test]
    async fn the_wrong_key_has_nothing_to_do_with_the_real_one() {
        let seen = Arc::new(Mutex::new(String::new()));
        let keep = seen.clone();
        let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
            let auth = headers[axum::http::header::AUTHORIZATION].to_str().unwrap();
            *keep.lock().unwrap() = auth.to_string();
            async { axum::http::StatusCode::UNAUTHORIZED }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await });
        let http = crate::runtime::health::loopback_client().unwrap();
        assert!(super::identity(&http, "m", port).await.is_ok());
        assert_eq!(
            *seen.lock().unwrap(),
            format!("Bearer {}", super::WRONG_KEY)
        );
    }
}
