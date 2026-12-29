//! The admin API (REQ-DMN-003): served on a peer-checked Unix socket and on the loopback
//! listener behind the admin token. Routes that act on the host arrive with the client work.
use super::server::{HostFacts, Shared};
use crate::proxy::auth::UdsPeer;
use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use axum::{Json, Router, extract::State, routing::get};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::net::{UnixListener, UnixStream};

/// REQ-SEC-008/AC2: only the daemon's own user may talk to it over the socket.
pub fn peer_allowed(peer_uid: u32, daemon_uid: u32) -> bool {
    peer_uid == daemon_uid
}

/// REQ-SEC-010/AC2: the refusal message when the daemon would run as root unasked.
pub fn root_refusal(euid: u32, allow_root: bool) -> Option<&'static str> {
    (euid == 0 && !allow_root).then_some(
        "lazyllama: refusing to run the daemon as root; run it as a normal user (pass --allow-root to override)",
    )
}

/// A Unix listener that drops connections from other users before reading a byte.
pub struct PeerCheckedUds {
    inner: UnixListener,
    daemon_uid: u32,
}

impl PeerCheckedUds {
    pub fn new(inner: UnixListener, daemon_uid: u32) -> Self {
        PeerCheckedUds { inner, daemon_uid }
    }
}

impl Listener for PeerCheckedUds {
    type Io = UnixStream;
    type Addr = UdsPeer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => match stream.peer_cred() {
                    Ok(c) if peer_allowed(c.uid(), self.daemon_uid) => {
                        return (stream, UdsPeer { uid: c.uid() });
                    }
                    Ok(c) => tracing::warn!(
                        peer_uid = c.uid(),
                        "daemon: rejected a socket connection from another user (REQ-SEC-008)"
                    ),
                    Err(e) => tracing::warn!("daemon: socket peer credentials unreadable: {e}"),
                },
                Err(e) => {
                    tracing::error!("daemon: socket accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(ACCEPT_RETRY_MS)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(UdsPeer {
            uid: self.daemon_uid,
        })
    }
}

/// Pause after a failed accept (e.g. EMFILE) so the loop cannot spin.
const ACCEPT_RETRY_MS: u64 = 100;

impl Connected<IncomingStream<'_, PeerCheckedUds>> for UdsPeer {
    fn connect_info(stream: IncomingStream<'_, PeerCheckedUds>) -> Self {
        *stream.remote_addr()
    }
}

/// Bind the daemon socket with mode 0600. A leftover socket from a dead daemon is removed; a
/// socket that still answers belongs to a running daemon and is an error.
pub fn bind_socket(path: &std::path::Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("{} is in use by a running daemon", path.display()),
            ));
        }
        std::fs::remove_file(path)?;
    }
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// Settings a client needs to draw the v0.2 screens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientSettings {
    pub host: String,
    pub port: u16,
    pub service_name: String,
    pub default_ngl: i32,
    pub default_ctx: i32,
    pub router_ini: Option<String>,
    pub term_grace_ms: u64,
    pub control_port: u16,
}

/// `GET /admin/session`: what a client needs when it attaches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub host: HostFacts,
    pub settings: ClientSettings,
    pub recent_logs: Vec<String>,
}

/// One row of `GET /admin/profiles`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub id: String,
    pub model: String,
    pub offload: bool,
    pub est_vram_gb: Option<f64>,
    pub est_ram_gb: Option<f64>,
}

impl ProfileInfo {
    /// The rows of the profiles of `cfg`, by ID.
    pub(super) fn all(cfg: &crate::config::ConfigV2) -> Vec<Self> {
        cfg.profiles
            .iter()
            .map(|(id, p)| Self {
                id: id.clone(),
                model: p.model.to_string_lossy().into_owned(),
                offload: cfg.legacy.offload_profiles.contains(id),
                est_vram_gb: p.est_vram_gb,
                est_ram_gb: p.est_ram_gb,
            })
            .collect()
    }
}

pub struct AdminCtx {
    pub shared: Arc<Shared>,
    /// `None` only in tests that serve the admin routes without a runtime.
    pub runtime: Option<Arc<crate::runtime::Runtime>>,
    /// Producer channel into the daemon hub (log lines and model changes from moved actions).
    pub events_tx: tokio::sync::mpsc::Sender<crate::events::Event>,
    pub upstream: super::actions::Upstream,
    pub settings: ClientSettings,
    pub profiles: Vec<ProfileInfo>,
    /// `None` only in tests that serve the admin routes without a config.
    pub reload: Option<Arc<super::reload::ReloadCtx>>,
    /// The control API, for the oracle decision `profile apply` reports.
    pub api: Option<Arc<crate::proxy::ControlApi>>,
}

/// The `/admin/*` routes, with their state applied (merged into the proxy router).
pub fn routes(ctx: Arc<AdminCtx>) -> Router {
    Router::new()
        .route("/admin/session", get(session))
        .route("/admin/profiles", get(profiles))
        .route("/admin/events", get(events))
        .route("/admin/runtime/{verb}", axum::routing::post(runtime_verb))
        .route("/admin/config/reload", axum::routing::post(config_reload))
        .merge(super::actions::routes())
        .merge(super::runtime_admin::routes())
        .with_state(ctx)
}

async fn session(State(ctx): State<Arc<AdminCtx>>) -> Json<SessionInfo> {
    Json(SessionInfo {
        host: ctx.shared.host.clone(),
        settings: ctx.settings.clone(),
        recent_logs: ctx.shared.recent_logs(),
    })
}

async fn events(State(ctx): State<Arc<AdminCtx>>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let shared = ctx.shared.clone();
    super::events::sse(ctx.shared.events.subscribe(), move || {
        shared.stopping.load(std::sync::atomic::Ordering::SeqCst)
    })
    .into_response()
}

/// `POST /admin/runtime/{start,stop,restart,emergency-stop}` (REQ-SVC-005, REQ-PROC-008).
async fn runtime_verb(
    State(ctx): State<Arc<AdminCtx>>,
    axum::extract::Path(verb): axum::extract::Path<String>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(rt) = &ctx.runtime else {
        return crate::error::ApiError::new(
            crate::error::ErrorCode::RuntimeNotFound,
            "no runtime is configured",
        )
        .into_response();
    };
    // the body is optional and only `restart` reads it: a stop is never refused
    let body = serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
    let mark = body.get("stop_mark").filter(|m| !m.is_null());
    let mark = mark.map(|m| m.as_str().map_or_else(|| m.to_string(), str::to_string));
    super::detached::to_the_end(ctx.shared.clone(), run_verb(rt.clone(), verb, mark)).await
}

async fn run_verb(
    rt: Arc<crate::runtime::Runtime>,
    verb: String,
    mark: Option<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let result = match verb.as_str() {
        "emergency-stop" => return Json(rt.emergency_stop().await).into_response(),
        "start" => rt.start().await,
        "stop" => rt.stop().await,
        "restart" => rt.restart_since(mark.as_deref()).await,
        other => {
            return crate::error::ApiError::new(
                crate::error::ErrorCode::EndpointNotSupported,
                format!("/admin/runtime/{other} is not supported"),
            )
            .into_response();
        }
    };
    match result {
        Ok(()) => Json(serde_json::json!({ "ok": true, "verb": verb, "mode": rt.mode_name() }))
            .into_response(),
        Err(e) => {
            let code = if e == crate::runtime::stop_mark::STOPPED_MEANWHILE {
                crate::error::ErrorCode::ProcessChanged
            } else {
                crate::error::ErrorCode::RuntimeStartFailed
            };
            crate::error::ApiError::new(code, e).into_response()
        }
    }
}

/// `POST /admin/config/reload` (REQ-CFG-011): the same path as SIGHUP.
async fn config_reload(State(ctx): State<Arc<AdminCtx>>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(reload) = &ctx.reload else {
        return crate::error::ApiError::new(
            crate::error::ErrorCode::EndpointNotSupported,
            "this admin API has no config to reload",
        )
        .into_response();
    };
    match super::reload::reload_config(reload).await {
        Ok(r) => Json(serde_json::json!({
            "ok": true,
            "revision": r.revision,
            "pending_restart": r.pending_restart,
        }))
        .into_response(),
        Err(e) => {
            crate::error::ApiError::new(crate::error::ErrorCode::ConfigInvalid, e).into_response()
        }
    }
}

/// The profiles of the running config, so that a reload shows at once (REQ-CFG-011).
async fn profiles(State(ctx): State<Arc<AdminCtx>>) -> Json<Vec<ProfileInfo>> {
    match &ctx.reload {
        Some(reload) => {
            let cfg: Arc<crate::config::ConfigV2> = reload.config().await;
            Json(ProfileInfo::all(&cfg))
        }
        None => Json(ctx.profiles.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-SEC-008/AC2
    #[test]
    fn only_the_daemon_uid_is_allowed() {
        assert!(peer_allowed(1000, 1000));
        assert!(!peer_allowed(1001, 1000));
        assert!(!peer_allowed(0, 1000));
    }

    /// Verifies: REQ-SEC-010/AC2
    #[test]
    fn root_refused_without_allow_root() {
        assert!(root_refusal(0, false).is_some());
        assert!(root_refusal(0, true).is_none());
        assert!(root_refusal(1000, false).is_none());
    }
}
