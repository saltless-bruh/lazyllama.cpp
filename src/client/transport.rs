//! Finding and talking to the daemon.
use crate::daemon::admin::SessionInfo;
use crate::daemon::paths::RuntimePaths;
use crate::daemon::wire::WireEvent;
use serde_json::Value;
use std::time::Duration;

/// How long one connection attempt may take before the endpoint counts as down. Short, so the
/// OFFLINE screen and `status` answer quickly when no daemon runs.
const CONNECT_MS: u64 = 1_000;
/// A read (session, status, lists): past it, a daemon that accepted is reported as not
/// answering.
const READ_MS: u64 = 10_000;
/// An action may wait for a process grace period or a runtime stop (≤ 2 × term grace + probe).
const ACTION_MS: u64 = 120_000;
/// In every message about a daemon that took the connection: it is there.
pub const DAEMON_AT: &str = "the daemon at ";

/// Where to see what a change at `path` did: the end of the "result unknown" message.
/// `lazyllama status` does not show every change.
fn how_to_check(path: &str) -> String {
    let command = match path {
        "/admin/profile/derive-baseline" => "lazyllama profile list",
        "/admin/runtime/promote" => "lazyllama runtime list",
        "/admin/runtime/validate" => {
            return "a finished validation writes a new file in `validation/` under \
                    `storage.data_dir` (default: the state directory), and `lazyllama status` \
                    shows whether the main runtime is back"
                .into();
        }
        "/admin/hotswap" => {
            // only a finished load sets `resident`: not a load under way
            return "`lazyllama status` shows the model under `resident` once it is loaded; \
                    until then the load may still be in progress, so do not send it again \
                    at once (a failed load is an error line in the TUI log, and `resident` then \
                    keeps the old model only while the runtime still lists it)"
                .into();
        }
        "/admin/crash-dump" => {
            return "look for `lazyllama_crash_<time>.txt` in `crash/` under `storage.data_dir` \
                    (default: the state directory)"
                .into();
        }
        p if p.starts_with("/admin/processes/") => "lazyllama process list",
        p => match p.strip_prefix("/admin/profile/") {
            Some(rest) => match rest.strip_suffix("/params") {
                // an ID with an escape in the path is not one to type
                Some(id) if !id.contains('%') => {
                    return format!("`lazyllama profile show {id}` shows the state");
                }
                Some(_) => "lazyllama profile show <id>",
                None => "lazyllama status",
            },
            None => "lazyllama status",
        },
    };
    format!("`{command}` shows the state")
}

/// Every endpoint tried, in order, when none answered (REQ-TUI-001/AC2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offline {
    pub tried: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    Offline(Offline),
    /// The daemon is there, as it took the connection, and did not answer within the limit:
    /// unreachable, but not absent.
    NoAnswer {
        endpoint: String,
        limit: Duration,
    },
    /// The daemon is there, and its answer was cut off or is not JSON.
    BrokenAnswer {
        endpoint: String,
        why: String,
    },
    /// A change was sent and its answer was lost, so it may or may not be made. `check` says
    /// where to see which.
    Unknown {
        cause: Box<ClientError>,
        check: String,
    },
    Unauthorized(String),
    /// The daemon refused or could not do it: any answer with the daemon's own error code, and
    /// HTTP 409, 422, 502, 503, 507 without one. `code` is that code when it sent one.
    Rejected {
        code: Option<String>,
        message: String,
    },
    Http(u16, String),
    Decode(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Offline(o) => write!(f, "OFFLINE: no daemon at {}", o.tried.join(", ")),
            ClientError::NoAnswer { endpoint, limit } => write!(
                f,
                "{DAEMON_AT}{endpoint} did not answer within {} s",
                limit.as_secs()
            ),
            ClientError::BrokenAnswer { endpoint, why } => write!(
                f,
                "the answer of {DAEMON_AT}{endpoint} could not be read: {why}"
            ),
            ClientError::Unknown { cause, check } => {
                write!(f, "{cause}; the result is unknown: {check}")
            }
            ClientError::Unauthorized(m) => write!(f, "unauthorized: {m}"),
            ClientError::Rejected { message, .. } => write!(f, "rejected: {message}"),
            ClientError::Http(c, m) => write!(f, "HTTP {c}: {m}"),
            ClientError::Decode(m) => write!(f, "bad response: {m}"),
        }
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: String,
    bearer: Option<String>,
    /// Where this client is connected (`unix:<path>` or `http://127.0.0.1:<port>`).
    pub endpoint: String,
}

/// Connect over the socket, else loopback with the admin token, and fetch the session.
pub async fn connect(
    paths: Option<&RuntimePaths>,
    control_port: u16,
) -> Result<(Client, SessionInfo), ClientError> {
    let mut tried = Vec::new();
    if let Some(p) = paths {
        let endpoint = format!("unix:{}", p.socket.display());
        tried.push(endpoint.clone());
        if let Ok(http) = builder().unix_socket(p.socket.clone()).build() {
            let c = Client {
                http,
                base: "http://lazyllama".into(),
                bearer: None,
                endpoint,
            };
            match c.session().await {
                Ok(s) => return Ok((c, s)),
                Err(ClientError::Offline(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    let base = format!("http://127.0.0.1:{control_port}");
    tried.push(base.clone());
    let token = paths
        .and_then(|p| std::fs::read_to_string(&p.token).ok())
        .map(|t| t.trim().to_string());
    let http = builder()
        .build()
        .map_err(|e| ClientError::Decode(e.to_string()))?;
    let c = Client {
        http,
        base: base.clone(),
        bearer: token,
        endpoint: base,
    };
    match c.session().await {
        Ok(s) => Ok((c, s)),
        Err(ClientError::Offline(_)) => Err(ClientError::Offline(Offline { tried })),
        Err(e) => Err(e),
    }
}

fn builder() -> reqwest::ClientBuilder {
    // The daemon is local: an HTTP(S)_PROXY from the environment must not see it.
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(CONNECT_MS))
}

impl Client {
    /// Whether status shows the runtime as stopped: what an operator's stop leaves behind.
    pub async fn runtime_stopped(&self) -> Result<bool, ClientError> {
        let status = self.get("/v1/status").await?;
        Ok(status["runtime"]["health"] == "stopped")
    }

    pub async fn session(&self) -> Result<SessionInfo, ClientError> {
        let v = self.get("/admin/session").await?;
        serde_json::from_value(v).map_err(|e| ClientError::Decode(e.to_string()))
    }

    pub async fn get(&self, path: &str) -> Result<Value, ClientError> {
        let req = self.http.get(format!("{}{path}", self.base));
        self.send(req, Some(Duration::from_millis(READ_MS)), false)
            .await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        self.change(path, body, Some(Duration::from_millis(ACTION_MS)))
            .await
    }

    /// POST with no time limit: a switch waits for streams to end, and the operator ends the
    /// wait (Ctrl-C), not a timer (REQ-RT-010/AC1).
    pub async fn post_unbounded(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        self.change(path, body, None).await
    }

    /// A POST: an answer that is lost leaves its result unknown. A `dry_run` changes nothing.
    async fn change(
        &self,
        path: &str,
        body: &Value,
        limit: Option<Duration>,
    ) -> Result<Value, ClientError> {
        let req = self.http.post(format!("{}{path}", self.base)).json(body);
        self.send(req, limit, true).await.map_err(|e| match e {
            ClientError::NoAnswer { .. } | ClientError::BrokenAnswer { .. }
                if body["dry_run"] != true =>
            {
                ClientError::Unknown {
                    cause: Box::new(e),
                    check: how_to_check(path),
                }
            }
            e => e,
        })
    }

    async fn send(
        &self,
        mut req: reqwest::RequestBuilder,
        limit: Option<Duration>,
        post: bool,
    ) -> Result<Value, ClientError> {
        if let Some(limit) = limit {
            req = req.timeout(limit);
        }
        if let Some(b) = &self.bearer {
            req = req.bearer_auth(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| self.send_error(e, limit, post))?;
        let code = resp.status().as_u16();
        let success = resp.status().is_success();
        let body: Value = match resp.bytes().await {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(e) if success => return Err(self.broken(e.to_string())),
                Err(_) => Value::Null, // an error page: the status says what happened
            },
            // never an empty answer: the caller would read it as an empty list, or as done
            Err(e) if success => return Err(self.body_error(e, limit)),
            Err(_) => Value::Null,
        };
        let message = body["error"]["message"]
            .as_str()
            .map_or_else(|| body.to_string(), str::to_string);
        // a refusal is one whatever its status (design §15); INTERNAL is a fault, not a refusal
        let refusal = body["error"]["code"]
            .as_str()
            .filter(|c| *c != "INTERNAL")
            .map(str::to_string);
        match code {
            200..=299 => Ok(body),
            401 | 403 => Err(ClientError::Unauthorized(message)),
            _ if refusal.is_some() => Err(ClientError::Rejected {
                code: refusal,
                message,
            }),
            409 | 422 | 502 | 503 | 507 => Err(ClientError::Rejected {
                code: None,
                message,
            }),
            _ => Err(ClientError::Http(code, message)),
        }
    }

    /// The request got no response at all.
    fn send_error(&self, e: reqwest::Error, limit: Option<Duration>, post: bool) -> ClientError {
        match limit {
            _ if e.is_connect() => self.transport_error(e),
            Some(limit) if e.is_timeout() => self.no_answer(limit),
            // the connection was taken and then lost: the daemon may have the request
            _ if post && e.is_request() => {
                self.broken("the connection closed with no answer".into())
            }
            _ => self.transport_error(e),
        }
    }

    fn body_error(&self, e: reqwest::Error, limit: Option<Duration>) -> ClientError {
        match limit {
            Some(limit) if e.is_timeout() => self.no_answer(limit),
            _ => self.broken(e.to_string()),
        }
    }

    fn no_answer(&self, limit: Duration) -> ClientError {
        ClientError::NoAnswer {
            endpoint: self.endpoint.clone(),
            limit,
        }
    }

    fn broken(&self, why: String) -> ClientError {
        ClientError::BrokenAnswer {
            endpoint: self.endpoint.clone(),
            why,
        }
    }

    fn transport_error(&self, e: reqwest::Error) -> ClientError {
        if e.is_connect() || e.is_timeout() || e.is_request() {
            ClientError::Offline(Offline {
                tried: vec![self.endpoint.clone()],
            })
        } else {
            ClientError::Decode(e.to_string())
        }
    }

    /// Follow `/admin/events`, calling `sink` per event, until the stream ends.
    pub async fn follow_events(&self, mut sink: impl FnMut(WireEvent)) -> Result<(), ClientError> {
        let mut req = self.http.get(format!("{}/admin/events", self.base));
        if let Some(b) = &self.bearer {
            req = req.bearer_auth(b);
        }
        let mut resp = req.send().await.map_err(|e| self.transport_error(e))?;
        if !resp.status().is_success() {
            return Err(ClientError::Http(resp.status().as_u16(), "events".into()));
        }
        let mut buf = String::new();
        while let Ok(Some(chunk)) = resp.chunk().await {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            for w in super::events::drain_messages(&mut buf) {
                sink(w);
            }
        }
        Ok(())
    }
}
