#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! The TUI hot-swap talks to the raw router with the router's own key, never the daemon client
//! key, and never sends a bearer off-host (REQ-SEC-012/AC1, INV-06, INV-16).
use axum::{Router, extract::State, http::HeaderMap, routing::post};
use lazyllama::hotswap::{direct_router_bearer, warm_load};
use std::sync::{Arc, Mutex};

/// Verifies: REQ-SEC-012/AC1 — the router's key goes only to a loopback router, only when enabled
#[test]
fn the_router_key_is_sent_only_to_loopback_and_only_when_enabled() {
    for host in ["127.0.0.1", "localhost", "::1", "[::1]", "127.0.0.9"] {
        assert_eq!(
            direct_router_bearer(host, true, Some("router-key")).as_deref(),
            Some("router-key"),
            "{host}"
        );
    }
    assert_eq!(
        direct_router_bearer("127.0.0.1", false, Some("router-key")),
        None
    );
    assert_eq!(direct_router_bearer("127.0.0.1", true, None), None);
    for host in [
        "100.64.1.2",
        "example.com",
        "0.0.0.0",
        "192.168.1.5",
        "localhost.evil.com",
    ] {
        assert_eq!(
            direct_router_bearer(host, true, Some("router-key")),
            None,
            "{host} must never receive a bearer"
        );
    }
}

type Seen = Arc<Mutex<Vec<(Option<String>, String)>>>;

async fn spawn_router() -> (u16, Seen) {
    let seen: Seen = Arc::default();
    async fn chat(State(seen): State<Seen>, h: HeaderMap, body: String) -> &'static str {
        let auth = h
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string());
        seen.lock().unwrap().push((auth, body));
        "{}"
    }
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(seen.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (port, seen)
}

/// Verifies: REQ-SEC-012/AC1 — the warm-up request carries the router key, and a model id with a quote stays valid JSON
#[tokio::test]
async fn warm_load_sends_the_router_key_not_the_client_key() {
    let (port, seen) = spawn_router().await;
    warm_load("127.0.0.1", port, Some("router-key".into()), "we\"ird")
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0.as_deref(), Some("Bearer router-key"));
    let body: serde_json::Value = serde_json::from_str(&seen[0].1).unwrap();
    assert_eq!(body["model"], "we\"ird");
    assert_eq!(body["max_tokens"], 1);
}

/// Verifies: REQ-SEC-012/AC1 — without a router key no Authorization header is sent
#[tokio::test]
async fn warm_load_without_a_key_sends_no_authorization() {
    let (port, seen) = spawn_router().await;
    warm_load("127.0.0.1", port, None, "m").await.unwrap();
    assert_eq!(seen.lock().unwrap()[0].0, None);
}

/// Verifies: REQ-ERR-005/AC1 — a non-2xx router answer is an error, not a silent success
#[tokio::test]
async fn warm_load_reports_a_refusal() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async { (axum::http::StatusCode::UNAUTHORIZED, "no") }),
    );
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let e = warm_load("127.0.0.1", port, None, "m").await.unwrap_err();
    assert!(e.contains("401"), "{e}");
}

const CHILD: &str = "LAZYLLAMA_TEST_PROXY_CHILD";

/// The half of the proxy test that runs in a child process, whose environment names a proxy.
/// Without `CHILD` set (a normal test run) it does nothing.
#[tokio::test]
async fn proxy_child_sends_a_hot_swap_and_a_strike() {
    let Ok(port) = std::env::var(CHILD) else {
        return;
    };
    let port: u16 = port.parse().unwrap();
    warm_load("127.0.0.1", port, Some("router-key".into()), "m")
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let payload = r#"{"model":"m","messages":[]}"#.to_string();
    lazyllama::interrogate::strike(port, Some("client-key".into()), payload, tx).await;
    while let Some(event) = rx.recv().await {
        let event = format!("{event:?}");
        assert!(!event.starts_with("Error"), "{event}");
    }
}

/// Verifies: REQ-SEC-012/AC1
///
/// Neither the hot-swap nor the interrogator hands a request, and its key, to an HTTP proxy that
/// the environment names.
#[tokio::test]
async fn a_configured_http_proxy_never_sees_the_keys() {
    let (port, seen) = spawn_router().await;
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let hits = Arc::new(Mutex::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((connection, _)) = proxy.accept().await {
            *counted.lock().unwrap() += 1;
            drop(connection);
        }
    });
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "proxy_child_sends_a_hot_swap_and_a_strike"])
        .arg("--nocapture")
        .env(CHILD, port.to_string())
        .env("HTTP_PROXY", &url)
        .env("http_proxy", &url)
        .env("ALL_PROXY", &url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env_remove("REQUEST_METHOD")
        .kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), child.output())
        .await
        .expect("the child never ended")
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(*hits.lock().unwrap(), 0, "the proxy was asked: {said}");
    assert!(out.status.success(), "{said}");
    let auths: Vec<_> = seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert_eq!(
        auths,
        [
            Some("Bearer router-key".to_string()),
            Some("Bearer client-key".to_string())
        ]
    );
}
