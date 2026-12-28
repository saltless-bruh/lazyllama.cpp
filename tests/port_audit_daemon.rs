#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! The port audit of the real daemon takes its own runtime as its own, whatever the server file
//! is called: a real `ss`, and `fake-llama-server` under another name.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::fake_bin;
use std::time::Duration;

/// The text of the next audit that found a listener.
async fn audit(d: &DaemonProc) -> String {
    let client = reqwest::Client::builder()
        .unix_socket(d.runtime_dir().join("lazyllama/lazyllama.sock"))
        .build()
        .unwrap();
    let mut events = client
        .get("http://lazyllama/admin/events")
        .send()
        .await
        .unwrap();
    let mut seen = String::new();
    let found = tokio::time::timeout(Duration::from_secs(60), async {
        while let Ok(Some(chunk)) = events.chunk().await {
            seen.push_str(&String::from_utf8_lossy(&chunk));
            // only whole lines; an audit before the runtime listens says OFFLINE
            let whole = seen.rfind('\n').map_or("", |i| &seen[..i]);
            let text = whole.lines().find(|l| {
                l.contains("\"kind\":\"port_audit\"")
                    && (l.contains("SECURE") || l.contains("BLOCKED"))
            });
            if let Some(line) = text {
                return line.to_string();
            }
        }
        String::new()
    })
    .await;
    found.unwrap_or_else(|_| panic!("no audit of a listener:\n{}", d.log()))
}

/// The server is a symlink with a name longer than the 15 bytes that the kernel keeps.
#[tokio::test]
async fn the_daemons_own_runtime_is_secure_under_another_file_name() {
    let root = ShortDir::new("pa");
    let server = root.0.join("llama-server-performance-lab");
    std::os::unix::fs::symlink(fake_bin(), &server).unwrap();
    let control = free_port();
    let config = format!(
        "schema_version = 2\n[daemon]\nport = {control}\ndefault_runtime = \"r\"\n\
         service_name = \"lazyllama-test-none\"\n[security]\nrequire_auth = false\n\
         [upstream]\nport = {}\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = {server:?}\n",
        free_port(),
    );
    let state = root.0.join("state").display().to_string();
    let d = DaemonProc::start_config(control, &config, &[("XDG_STATE_HOME", &state)]);
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let line = audit(&d).await;
    assert!(line.contains("SECURE (llama-server bound)"), "{line}");
}
