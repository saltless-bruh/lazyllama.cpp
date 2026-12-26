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
                "the daemon at {endpoint} did not answer within {} s",
                limit.as_secs()
            ),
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
    pub async fn session(&self) -> Result<SessionInfo, ClientError> {
        let v = self.get("/admin/session").await?;
        serde_json::from_value(v).map_err(|e| ClientError::Decode(e.to_string()))
    }

    pub async fn get(&self, path: &str) -> Result<Value, ClientError> {
        let req = self.http.get(format!("{}{path}", self.base));
        self.send(req, Some(Duration::from_millis(READ_MS))).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        let req = self.http.post(format!("{}{path}", self.base)).json(body);
        self.send(req, Some(Duration::from_millis(ACTION_MS))).await
    }

    /// POST with no time limit: a switch waits for streams to end, and the operator ends the
    /// wait (Ctrl-C), not a timer (REQ-RT-010/AC1).
    pub async fn post_unbounded(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        let req = self.http.post(format!("{}{path}", self.base)).json(body);
        self.send(req, None).await
    }

    async fn send(
        &self,
        mut req: reqwest::RequestBuilder,
        limit: Option<Duration>,
    ) -> Result<Value, ClientError> {
        if let Some(limit) = limit {
            req = req.timeout(limit);
        }
        if let Some(b) = &self.bearer {
            req = req.bearer_auth(b);
        }
        let resp = req.send().await.map_err(|e| match limit {
            Some(limit) if e.is_timeout() && !e.is_connect() => ClientError::NoAnswer {
                endpoint: self.endpoint.clone(),
                limit,
            },
            _ => self.transport_error(e),
        })?;
        let code = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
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
