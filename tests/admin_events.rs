#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.4: `/admin/events` never lets a slow client slow the daemon; the client is told `lagged`.
use lazyllama::daemon::admin::{AdminCtx, ClientSettings, routes};
use lazyllama::daemon::server::{EVENT_CAPACITY, HostFacts, RuntimeModeName, Shared};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn shared() -> Arc<Shared> {
    Shared::new(
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 4,
            ram_total_gb: 8.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        },
        RuntimeModeName::External,
    )
}

async fn serve(shared: Arc<Shared>) -> String {
    let ctx = Arc::new(AdminCtx {
        shared,
        runtime: None,
        api: None,
        events_tx: tokio::sync::mpsc::channel(1).0,
        upstream: lazyllama::daemon::actions::Upstream {
            host: "127.0.0.1".into(),
            port: 8080,
            infer_bearer: None,
            managed: false,
            service_name: "x".into(),
            router_ini: None,
        },
        settings: ClientSettings {
            host: "127.0.0.1".into(),
            port: 8080,
            service_name: "x".into(),
            default_ngl: 0,
            default_ctx: 0,
            router_ini: None,
            term_grace_ms: 0,
            control_port: 0,
        },
        profiles: vec![],
        reload: None,
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, routes(ctx)).await });
    base
}

/// Verifies: REQ-DMN-004/AC1, REQ-DMN-004/AC2
#[tokio::test]
async fn stalled_consumer_does_not_block_daemon() {
    let s = shared();
    let base = serve(s.clone()).await;
    let http = reqwest::Client::new();
    let mut stalled = http
        .get(format!("{base}/admin/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(stalled.status(), 200);
    assert!(
        stalled.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );

    let line = "x".repeat(512);
    let t = Instant::now();
    for i in 0..EVENT_CAPACITY * 10 {
        s.log(format!("{i} {line}"));
    }
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "logging blocked on a stalled client"
    );
    let t = Instant::now();
    let r = http
        .get(format!("{base}/admin/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "daemon slow while a client stalls"
    );

    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !seen.contains("event: lagged") && Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(2), stalled.chunk()).await {
            Ok(Ok(Some(c))) => seen.push_str(&String::from_utf8_lossy(&c)),
            _ => break,
        }
    }
    let at = seen.find("event: lagged").expect("a lagged notice");
    assert!(
        seen[at..].contains("\"dropped\":"),
        "{}",
        &seen[at..at + 80]
    );
}
