#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! The limits of the TCP listener of the real daemon (§6 `listener.*`): the cap on open
//! connections holds, and the operator's Unix socket is not under it.
mod common;

use common::daemon_proc::{DaemonProc, free_port};
use lazyllama::config::MAX_CONNECTIONS;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn ask(port: u16) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    s
}

/// True when the status line of an answer arrives within `budget`.
async fn answered(s: &mut TcpStream, budget: Duration) -> bool {
    let mut status = [0u8; 12];
    match tokio::time::timeout(budget, s.read_exact(&mut status)).await {
        Ok(read) => {
            read.unwrap();
            assert_eq!(&status, b"HTTP/1.1 200");
            true
        }
        Err(_) => false,
    }
}

/// The held connections are answered and then idle: the daemon closes an idle one after
/// `listener.idle_connection_ms` (120 s), far longer than this test takes.
#[tokio::test]
async fn the_tcp_listener_holds_no_more_than_the_cap_and_the_socket_still_answers() {
    let d = DaemonProc::start_setsid_on(free_port(), "");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let mut held = Vec::new();
    // the client of `wait_healthz` is gone; its connection closes before the last of these
    for i in 0..MAX_CONNECTIONS {
        let mut s = ask(d.control_port).await;
        assert!(answered(&mut s, Duration::from_secs(5)).await, "{i}");
        held.push(s);
    }
    let mut above = ask(d.control_port).await;
    assert!(!answered(&mut above, Duration::from_secs(1)).await);

    let socket = reqwest::Client::builder()
        .unix_socket(d.runtime_dir().join("lazyllama/lazyllama.sock"))
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let admin = socket.get("http://lazyllama/admin/events").send().await;
    assert_eq!(admin.unwrap().status().as_u16(), 200);

    held.pop();
    assert!(answered(&mut above, Duration::from_secs(5)).await);
}
