#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.10: clients that die mid-stream (TUI, CLI, event reader, inference client) leave the
//! daemon, the runtime and other in-flight inference untouched.
mod common;

use common::runtime_rig::{Managed, live_with_marker, start_managed};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::time::{Duration, Instant};

const PIECES: usize = 12;

fn scenario() -> String {
    let items: Vec<String> = (0..PIECES).map(|i| format!("\"q{i:02}\"")).collect();
    format!(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = [{}]\ndelay_ms = 300\n",
        items.join(", ")
    )
}

async fn status(m: &Managed) -> serde_json::Value {
    reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn ready() -> (Managed, serde_json::Value, Vec<u32>) {
    let m = start_managed(&scenario(), &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let v = status(&m).await;
        if v["runtime"]["health"] == "healthy" {
            let pids = live_with_marker(&m.marker).iter().map(|p| p.pid).collect();
            return (m, v, pids);
        }
        assert!(Instant::now() < end, "runtime never healthy");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn open_stream(m: &Managed) -> (reqwest::Response, String) {
    let mut r = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","stream":true,"messages":[{"role":"user","content":"x"}]}"#)
        .send()
        .await
        .unwrap();
    let first = String::from_utf8_lossy(&r.chunk().await.unwrap().unwrap()).to_string();
    (r, first)
}

async fn finish(mut r: reqwest::Response, mut body: String) -> String {
    while let Some(c) = r.chunk().await.unwrap() {
        body.push_str(&String::from_utf8_lossy(&c));
    }
    body
}

/// The stream completed, and state, runtime PIDs and tasks are as before.
async fn assert_unaffected(m: &Managed, before: &serde_json::Value, pids: &[u32], body: &str) {
    for i in 0..PIECES {
        assert!(
            body.contains(&format!("q{i:02}")),
            "piece q{i:02} lost:\n{body}"
        );
    }
    let after = status(m).await;
    assert_eq!(after["daemon_state"], before["daemon_state"]);
    let now: Vec<u32> = live_with_marker(&m.marker).iter().map(|p| p.pid).collect();
    assert_eq!(now, pids, "runtime processes changed");
    for t in after["tasks"].as_array().unwrap() {
        assert_eq!(t["state"], "running", "task disturbed: {t}");
    }
}

fn sigkill(pid: u32) {
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid as i32).unwrap(),
        rustix::process::Signal::KILL,
    )
    .unwrap();
}

/// Verifies: REQ-DMN-005/AC1, REQ-DMN-006/AC1
#[tokio::test]
async fn sigkill_tui_mid_stream() {
    let (m, before, pids) = ready().await;
    let (r, first) = open_stream(&m).await;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_saltnitor"));
    cmd.arg("tui");
    cmd.env("HOME", &m.d.home.0);
    cmd.env("XDG_RUNTIME_DIR", m.d.runtime_dir());
    cmd.env_remove("XDG_CONFIG_HOME");
    let mut tui = pty.slave.spawn_command(cmd).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await; // attached and following events
    sigkill(tui.process_id().unwrap());
    let _ = tui.wait();
    let body = finish(r, first).await;
    assert_unaffected(&m, &before, &pids, &body).await;
}

/// Verifies: REQ-DMN-005/AC1
#[tokio::test]
async fn sigkill_cli_mid_command() {
    let (m, before, pids) = ready().await;
    let (r, first) = open_stream(&m).await;
    for i in 0..20u64 {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_saltnitor"))
            .args(["process", "list", "--json"])
            .env("HOME", &m.d.home.0)
            .env("XDG_RUNTIME_DIR", m.d.runtime_dir())
            .env_remove("XDG_CONFIG_HOME")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(5 + i * 3));
        sigkill(c.id());
        let _ = c.wait();
    }
    let body = finish(r, first).await;
    assert_unaffected(&m, &before, &pids, &body).await;
}

/// Verifies: REQ-DMN-005/AC1
#[tokio::test]
async fn sigkill_admin_events_reader() {
    let (m, before, pids) = ready().await;
    let (r, first) = open_stream(&m).await;
    let sock = m.d.runtime_dir().join("saltnitor/saltnitor.sock");
    // A separate process holding /admin/events open over the socket, reading forever.
    let script = "import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\n\
                  s.sendall(b'GET /admin/events HTTP/1.1\\r\\nHost: s\\r\\n\\r\\n')\n\
                  while s.recv(4096): pass\n";
    let mut reader = std::process::Command::new("python3")
        .args(["-c", script])
        .arg(&sock)
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    sigkill(reader.id());
    let _ = reader.wait();
    let body = finish(r, first).await;
    assert_unaffected(&m, &before, &pids, &body).await;
}

/// Verifies: REQ-DMN-005/AC1
#[tokio::test]
async fn drop_sse_client_mid_stream() {
    let (m, before, pids) = ready().await;
    let (r, first) = open_stream(&m).await;
    let (other, _) = open_stream(&m).await;
    drop(other);
    let body = finish(r, first).await;
    assert_unaffected(&m, &before, &pids, &body).await;
}
