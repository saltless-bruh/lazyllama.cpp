#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A request over the size limit gets its 413 (REQ-PRX-017/AC1), also from a client that reads
//! the answer only after it has sent everything. The client here is a bare socket: it sends in
//! pieces with pauses, so a server that answers and closes early breaks its pipe every time.
mod common;

use common::{limits, raw, rig, scenario};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SMALL_LIMIT: u64 = 1_024;
const PIECE: usize = 100 * 1024;
/// Above `SMALL_LIMIT`, and above the 2 MiB that `/v1/ensure` takes.
const PIECES: usize = 30;
const PATHS: [&str; 3] = ["/v1/chat/completions", "/v1/embeddings", "/v1/ensure"];

async fn small_rig() -> common::Rig {
    let mut l = limits();
    l.max_body_bytes = SMALL_LIMIT;
    rig(scenario(raw(&["ok"], 0)), None, l).await
}

async fn open(base: &str, path: &str, headers: &str) -> TcpStream {
    let addr = base.trim_start_matches("http://");
    let mut s = TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n\
         connection: close\r\n{headers}\r\n\r\n"
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s
}

async fn answer(s: &mut TcpStream) -> String {
    let mut got = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(30), s.read_to_end(&mut got)).await;
    read.expect("no answer").expect("the connection was reset");
    String::from_utf8_lossy(&got).into_owned()
}

fn assert_413(got: &str, what: &str) {
    assert!(got.starts_with("HTTP/1.1 413 "), "{what}: {got}");
    assert!(got.contains("PAYLOAD_TOO_LARGE"), "{what}: {got}");
}

/// Verifies: REQ-PRX-017/AC1
#[tokio::test]
async fn a_client_that_sends_everything_first_gets_the_413() {
    let r = small_rig().await;
    let piece = vec![b' '; PIECE];
    for path in PATHS {
        for chunked in [false, true] {
            let what = format!("{path} chunked={chunked}");
            let length = if chunked {
                "transfer-encoding: chunked".to_string()
            } else {
                format!("content-length: {}", PIECE * PIECES)
            };
            let mut s = open(&r.base, path, &length).await;
            for n in 0..PIECES {
                let mut out = Vec::new();
                if chunked {
                    out.extend_from_slice(format!("{PIECE:x}\r\n").as_bytes());
                }
                out.extend_from_slice(&piece);
                if chunked {
                    out.extend_from_slice(b"\r\n");
                }
                let sent = s.write_all(&out).await;
                assert!(sent.is_ok(), "{what}: piece {n}: {sent:?}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if chunked {
                s.write_all(b"0\r\n\r\n").await.unwrap();
            }
            assert_413(&answer(&mut s).await, &what);
        }
    }
}

/// Verifies: REQ-PRX-017/AC1
///
/// A client that waits to be told to send is not told: it has its answer at once.
#[tokio::test]
async fn a_client_that_expects_continue_is_answered_without_sending() {
    let r = small_rig().await;
    // `/v1/ensure` reads before it knows the size, so it does ask for the body
    for path in ["/v1/chat/completions", "/v1/embeddings"] {
        let headers = format!("content-length: {}\r\nexpect: 100-continue", PIECE * PIECES);
        let started = Instant::now();
        let mut s = open(&r.base, path, &headers).await;
        let got = answer(&mut s).await;
        assert_413(&got, path);
        assert!(started.elapsed() < Duration::from_secs(5), "{path}");
    }
}

/// Verifies: REQ-PRX-017/AC1
///
/// A client that stops sending holds the request for a bounded time.
#[tokio::test]
async fn a_body_that_stalls_is_answered_after_the_time_bound() {
    let r = small_rig().await;
    let started = Instant::now();
    let length = format!("content-length: {}", PIECE * PIECES);
    let mut s = open(&r.base, "/v1/chat/completions", &length).await;
    s.write_all(&vec![b' '; PIECE]).await.unwrap();
    assert_413(&answer(&mut s).await, "stalled");
    let took = started.elapsed();
    assert!(took > Duration::from_secs(5), "not read at all: {took:?}");
    assert!(took < Duration::from_secs(20), "{took:?}");
}

/// Verifies: REQ-PRX-017/AC1
///
/// A client that sends without end is cut off after a bounded number of bytes.
#[tokio::test]
async fn an_endless_body_is_cut_off_after_the_byte_bound() {
    let r = small_rig().await;
    let length = "content-length: 4000000000";
    let mut s = open(&r.base, "/v1/chat/completions", length).await;
    let piece = vec![b' '; 1024 * 1024];
    let mut sent_mib = 0;
    while s.write_all(&piece).await.is_ok() {
        sent_mib += 1;
        assert!(sent_mib < 256, "still being read after {sent_mib} MiB");
    }
    assert!(sent_mib >= 64, "cut off early, after {sent_mib} MiB");
}
