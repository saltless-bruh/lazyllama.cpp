#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.6: the TUI is a client. It follows the daemon across a restart and, with no daemon,
//! shows OFFLINE and starts nothing.
mod common;

use common::{DaemonProc, ShortDir, free_control_port};
use lazyllama::daemon::paths::RuntimePaths;
use lazyllama::events::Event;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::Read;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

async fn next_online_or_offline(rx: &mut mpsc::Receiver<Event>) -> Event {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), rx.recv())
            .await
            .expect("an event within 15 s")
            .expect("bridge alive");
        if matches!(ev, Event::Online(_) | Event::Offline(_)) {
            return ev;
        }
    }
}

/// Verifies: REQ-TUI-001/AC1, REQ-TUI-001/AC2, REQ-DMN-007/AC2
#[tokio::test]
async fn bridge_reconnects_after_daemon_restart() {
    let mut d = DaemonProc::start_setsid("");
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let run = d.runtime_dir().display().to_string();
    let paths = RuntimePaths::from_env(&|k| (k == "XDG_RUNTIME_DIR").then(|| run.clone())).unwrap();
    let (tx, mut rx) = mpsc::channel(4096);
    let slot = lazyllama::tui::bridge::ClientSlot::default();
    let h = tokio::spawn(lazyllama::tui::bridge::run(
        Some(paths),
        d.control_port,
        tx,
        slot.clone(),
    ));
    assert!(matches!(
        next_online_or_offline(&mut rx).await,
        Event::Online(_)
    ));
    assert!(slot.read().unwrap().is_some());

    d.respawn();
    assert!(matches!(
        next_online_or_offline(&mut rx).await,
        Event::Offline(_)
    ));
    assert_eq!(d.wait_healthz(Duration::from_secs(10)).await, 200);
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if matches!(next_online_or_offline(&mut rx).await, Event::Online(_)) {
            break;
        }
        assert!(Instant::now() < end, "never reattached");
    }
    assert!(slot.read().unwrap().is_some());
    h.abort();
}

fn children_of(pid: u32) -> Vec<u32> {
    common::runtime_rig::all_procs()
        .into_iter()
        .filter(|p| p.ppid == pid && !p.zombie)
        .map(|p| p.pid)
        .collect()
}

/// Verifies: REQ-TUI-001/AC2, REQ-ARCH-005/AC1
#[test]
fn tui_offline_spawns_nothing() {
    let home = ShortDir::new("th");
    let run = ShortDir::new("tr");
    let port = free_control_port();
    std::fs::create_dir_all(home.0.join(".config/lazyllama")).unwrap();
    std::fs::write(
        home.0.join(".config/lazyllama/config.toml"),
        format!("control_port = {port}\n"),
    )
    .unwrap();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_lazyllama"));
    cmd.arg("tui");
    cmd.env("HOME", &home.0);
    cmd.env("XDG_RUNTIME_DIR", &run.0);
    cmd.env_remove("XDG_CONFIG_HOME");
    let mut child = pty.slave.spawn_command(cmd).unwrap();
    let mut reader = pty.master.try_clone_reader().unwrap();
    let screen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let s2 = screen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            s2.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    std::thread::sleep(Duration::from_secs(3));
    let pid = child.process_id().unwrap();
    let shown = screen.lock().unwrap().clone();
    assert!(shown.contains("OFFLINE"), "screen:\n{shown}");
    assert!(
        shown.contains(&format!("127.0.0.1:{port}")),
        "endpoints listed"
    );
    assert!(
        children_of(pid).is_empty(),
        "the TUI started a process: {:?}",
        children_of(pid)
    );
    assert!(
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "the TUI must not listen on the control port"
    );
    assert!(
        !run.0.join("lazyllama/lazyllama.sock").exists(),
        "no socket of its own"
    );
    let mut w = pty.master.take_writer().unwrap();
    std::io::Write::write_all(&mut w, b"q").unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "q did not quit the OFFLINE TUI");
        std::thread::sleep(Duration::from_millis(50));
    }
}
