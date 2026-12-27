//! One authentication layer for the whole router, driven by the Appendix A policy table
//! (REQ-SEC-001/002/004/005/011/015, REQ-PRX-016). Handlers contain no auth logic.
use super::helper_routes::ServedBy;
use super::keys::KeyStore;
use crate::config::KeyScope;
use crate::error::{ApiError, ErrorCode};
use crate::proxy::streaming::RequestId;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{Method, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub use super::redact::Redactor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    Public,
    Required,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    None,
    Inference,
    Admin,
}

#[derive(Debug, Clone, Copy)]
pub struct RoutePolicy {
    pub path: &'static str,
    pub methods: &'static [Method],
    pub auth: Auth,
    pub scope: Scope,
    /// `?token=` accepted only here, only on GET, only when `allow_query_token` (REQ-SEC-005/AC3).
    pub query_token_compat: bool,
}

/// A `POST` that needs a credential of the inference scope.
const fn inference_post(path: &'static str) -> RoutePolicy {
    RoutePolicy {
        path,
        methods: &[Method::POST],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: false,
    }
}

/// Appendix A, the P1 subset. A route exists only if it is listed here AND in
/// `control_api::HANDLER_PATHS`; `tests/auth_policy.rs` fails otherwise (REQ-SEC-001/AC3).
pub const POLICY: &[RoutePolicy] = &[
    RoutePolicy {
        path: "/healthz",
        methods: &[Method::GET],
        auth: Auth::Public,
        scope: Scope::None,
        query_token_compat: false,
    },
    RoutePolicy {
        path: "/v1/models",
        methods: &[Method::GET],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: false,
    },
    RoutePolicy {
        path: "/v1/status",
        methods: &[Method::GET],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: false,
    },
    RoutePolicy {
        path: "/v1/chat/completions",
        methods: &[Method::POST],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: false,
    },
    inference_post("/v1/embeddings"),
    inference_post("/v1/rerank"),
    RoutePolicy {
        path: "/v1/ensure",
        methods: &[Method::POST],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: false,
    },
    RoutePolicy {
        path: "/v1/ensure/stream",
        methods: &[Method::GET],
        auth: Auth::Required,
        scope: Scope::Inference,
        query_token_compat: true,
    },
];

/// Appendix A `/admin/*`: one rule for every admin route (UDS peer-cred or the admin token).
/// Kept apart from `POLICY`, which is the proxy's route table (REQ-PRX-001/AC1); the admin
/// routes live in the daemon (`daemon::admin`).
pub const ADMIN_POLICY: RoutePolicy = RoutePolicy {
    path: "/admin/*",
    methods: &[Method::GET, Method::POST],
    auth: Auth::Required,
    scope: Scope::Admin,
    query_token_compat: false,
};

pub fn policy_for(path: &str) -> Option<&'static RoutePolicy> {
    if path.starts_with("/admin/") {
        return Some(&ADMIN_POLICY);
    }
    POLICY.iter().find(|p| p.path == path)
}

/// A connection accepted on the daemon's Unix socket; the listener already checked the peer
/// UID (REQ-SEC-008/AC2), so such a request carries admin credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdsPeer {
    pub uid: u32,
}

/// The admin credential a request carried, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminCred {
    None,
    Uds,
    Token,
}

/// What the request presented, reduced to booleans so the decision is a pure function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presented {
    pub token_configured: bool,
    pub bearer_valid: bool,
    pub query_valid: bool,
    pub allow_query: bool,
    pub is_get: bool,
}

/// The policy decision (REQ-SEC-001/AC2) for a request without admin credentials.
pub fn decide(policy: &RoutePolicy, method: &Method, p: Presented) -> Result<(), ErrorCode> {
    decide_with_admin(policy, method, p, AdminCred::None)
}

/// The policy decision (REQ-SEC-001/AC2, REQ-SEC-007/AC1): `Ok` = pass, else the error code.
/// Admin credentials grant every scope; admin scope is never open, not even when no inference
/// token is configured, and inference keys never grant it.
pub fn decide_with_admin(
    policy: &RoutePolicy,
    method: &Method,
    p: Presented,
    admin: AdminCred,
) -> Result<(), ErrorCode> {
    if !policy.methods.contains(method) {
        return Err(ErrorCode::EndpointNotSupported);
    }
    if policy.auth == Auth::Public || admin != AdminCred::None {
        return Ok(());
    }
    if policy.scope == Scope::Admin {
        return Err(if p.bearer_valid {
            ErrorCode::AuthForbidden
        } else {
            ErrorCode::AuthRequired
        });
    }
    if !p.token_configured {
        return Ok(());
    }
    let via_query = policy.query_token_compat && p.allow_query && p.is_get && p.query_valid;
    if !(p.bearer_valid || via_query) {
        return Err(ErrorCode::AuthRequired);
    }
    match policy.scope {
        Scope::None | Scope::Inference => Ok(()),
        Scope::Admin => Err(ErrorCode::AuthForbidden), // inference keys never grant admin
    }
}

/// `Authorization: Bearer <token>` — scheme case-insensitive, one or more spaces (RFC 9110 §11.4).
pub fn bearer_from_header(value: &str) -> Option<&str> {
    let (scheme, rest) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let t = rest.trim_start_matches(' ');
    (!t.is_empty()).then_some(t)
}

/// Constant-time comparison (REQ-SEC-004). Length mismatch short-circuits, as `subtle` documents.
pub fn token_matches(expected: Option<&str>, presented: &str) -> bool {
    match expected {
        Some(e) => e.as_bytes().ct_eq(presented.as_bytes()).into(),
        None => false,
    }
}

fn query_token(uri: &Uri) -> Option<String> {
    uri.query()?
        .split('&')
        .find_map(|kv| kv.strip_prefix("token=").map(|v| v.to_string()))
}

/// The same URI without `token=` (REQ-SEC-005/AC3: redacted everywhere downstream).
fn strip_query_token(uri: &Uri) -> Uri {
    let Some(q) = uri.query() else {
        return uri.clone();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|kv| !kv.starts_with("token="))
        .collect();
    let pq = if kept.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), kept.join("&"))
    };
    pq.parse().unwrap_or_else(|_| uri.clone())
}

pub struct AuthState {
    token: Option<String>,
    /// Labeled keys (REQ-SEC-014), replaced live by a config reload.
    keys: Arc<KeyStore>,
    /// The daemon's admin token; `None` on a listener without the admin API (nothing grants admin).
    admin_token: Option<String>,
    allow_query_token: bool,
    log: Box<dyn Fn(String) + Send + Sync>,
    last_failure: Mutex<HashMap<IpAddr, Instant>>,
}

impl AuthState {
    pub fn new(
        token: Option<String>,
        allow_query_token: bool,
        log: impl Fn(String) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_admin(token, None, allow_query_token, log)
    }

    /// Like `new`, with the admin API enabled and guarded by `admin_token` (REQ-SEC-007).
    pub fn with_admin(
        token: Option<String>,
        admin_token: Option<String>,
        allow_query_token: bool,
        log: impl Fn(String) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Self::with_keys(
            token,
            admin_token,
            KeyStore::default().into(),
            allow_query_token,
            log,
        )
    }

    /// Like `with_admin`, also accepting the labeled `keys`.
    pub fn with_keys(
        token: Option<String>,
        admin_token: Option<String>,
        keys: Arc<KeyStore>,
        allow_query_token: bool,
        log: impl Fn(String) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            keys,
            token,
            admin_token,
            allow_query_token,
            log: Box::new(log),
            last_failure: Mutex::new(HashMap::new()),
        })
    }

    /// At most one line per peer per second (REQ-SEC-011/AC1); never the credential.
    fn log_failure(&self, peer: Option<SocketAddr>, method: &Method, path: &str, reason: &str) {
        let ip = peer.map(|p| p.ip());
        if let Some(ip) = ip
            && let Ok(mut m) = self.last_failure.lock()
        {
            let now = Instant::now();
            if m.get(&ip)
                .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(1))
            {
                return;
            }
            m.insert(ip, now);
        }
        let peer = peer.map_or_else(|| "unknown".to_string(), |p| p.to_string());
        (self.log)(format!(
            "auth: 401 listener=loopback peer={peer} {method} {path} ({reason})"
        ));
    }
}

pub async fn middleware(
    State(auth): State<Arc<AuthState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let rid = req.extensions().get::<RequestId>().map(|r| r.0.clone());
    // Every auth/route envelope carries the request id when the id layer ran (REQ-PRX-009/AC2).
    let with_id = move |e: ApiError| match &rid {
        Some(id) => e.request_id(id.clone()),
        None => e,
    };
    let Some(policy) = policy_for(&path) else {
        return with_id(ApiError::new(
            ErrorCode::EndpointNotSupported,
            format!("{path} is not supported"),
        ))
        .into_response();
    };
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(bearer_from_header);
    let key = bearer.and_then(|t| auth.keys.find(t));
    let control_valid = bearer.is_some_and(|t| token_matches(auth.token.as_deref(), t));
    let bearer_valid = control_valid || key.is_some();
    let admin_valid = bearer.is_some_and(|t| token_matches(auth.admin_token.as_deref(), t));
    let (admin, client) = if req.extensions().get::<ConnectInfo<UdsPeer>>().is_some() {
        (AdminCred::Uds, "uds".to_string())
    } else if admin_valid {
        (AdminCred::Token, "admin".to_string())
    } else if let Some(k) = key {
        let admin = if k.scope == KeyScope::Admin {
            AdminCred::Token
        } else {
            AdminCred::None
        };
        (admin, k.label)
    } else if control_valid {
        (AdminCred::None, "control-token".to_string())
    } else {
        (AdminCred::None, "anonymous".to_string())
    };
    let query_valid =
        query_token(req.uri()).is_some_and(|t| token_matches(auth.token.as_deref(), &t));
    let presented = Presented {
        token_configured: auth.token.is_some() || !auth.keys.is_empty() || auth.keys.require_auth(),
        bearer_valid,
        query_valid,
        allow_query: auth.allow_query_token,
        is_get: method == Method::GET,
    };
    match decide_with_admin(policy, &method, presented, admin) {
        Ok(()) => {
            if query_valid {
                *req.uri_mut() = strip_query_token(req.uri());
            }
            let resp = next.run(req).await;
            if policy.auth == Auth::Required {
                // REQ-SEC-014/AC2: the label is the client identity; never the secret.
                let status = resp.status().as_u16();
                let helper = ServedBy::suffix(&resp);
                tracing::info!("request: {method} {path} client={client} status={status}{helper}");
            }
            resp
        }
        Err(ErrorCode::AuthRequired) => {
            let peer = req
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0);
            let reason = if req.headers().contains_key(header::AUTHORIZATION) {
                "invalid credentials"
            } else {
                "no credentials"
            };
            auth.log_failure(peer, &method, &path, reason);
            with_id(ApiError::new(
                ErrorCode::AuthRequired,
                "missing or invalid credentials",
            ))
            .into_response()
        }
        Err(ErrorCode::AuthForbidden) => with_id(ApiError::new(
            ErrorCode::AuthForbidden,
            "this credential lacks the required scope",
        ))
        .into_response(),
        Err(code) => with_id(ApiError::new(
            code,
            format!("{method} {path} is not supported"),
        ))
        .into_response(),
    }
}
