#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.7: the v0.3 CLI commands against a real daemon: output, `--json`, exit codes.
mod common;

use common::DaemonProc;
use common::runtime_rig::{live_with_marker, start_managed};
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

/// A profile `A` with a model file on disk: the daemon lists only available profiles
/// (REQ-PRX-014/AC1), and it owns this file because the config names no external router.
fn profile() -> String {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("a.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    std::mem::forget(dir); // lives as long as the test process; removed with /tmp
    format!(
        "[profiles.A]\nmodel = \"{}\"\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n",
        model.display()
    )
}

fn cli(home: &Path, run: &Path, args: &[&str]) -> Output {
    assert_cmd::Command::cargo_bin("lazyllama")
        .unwrap()
        .args(args)
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", run)
        .env_remove("XDG_CONFIG_HOME")
        .timeout(Duration::from_secs(30))
        .output()
        .unwrap()
}

fn on(d: &DaemonProc, args: &[&str]) -> Output {
    cli(&d.home.0, d.runtime_dir(), args)
}

fn json(o: &Output) -> serde_json::Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&o.stdout)
        )
    })
}

async fn daemon() -> DaemonProc {
    let d = DaemonProc::start_setsid(&profile());
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    d
}

/// Verifies: REQ-CLI-001/AC1, REQ-CLI-002/AC1, REQ-CLI-003/AC1
#[tokio::test]
async fn status_json_reports_daemon_state() {
    let d = daemon().await;
    let o = on(&d, &["status", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(json(&o)["daemon_state"], "READY");
    let text = on(&d, &["status"]);
    let out = String::from_utf8_lossy(&text.stdout);
    assert!(out.contains("READY"), "{out}");
}

/// Verifies: REQ-CLI-003/AC1, REQ-DMN-007/AC2
#[test]
fn status_offline_exits_3_prints_offline() {
    let home = common::ShortDir::new("ch");
    let run = common::ShortDir::new("cr");
    std::fs::create_dir_all(home.0.join(".config/lazyllama")).unwrap();
    let port = common::free_control_port();
    std::fs::write(
        home.0.join(".config/lazyllama/config.toml"),
        format!("control_port = {port}\n"),
    )
    .unwrap();
    for args in [
        &["status"][..],
        &["status", "--json"][..],
        &["model", "list"][..],
    ] {
        let o = cli(&home.0, &run.0, args);
        assert_eq!(o.status.code(), Some(3), "{args:?}");
        assert!(
            String::from_utf8_lossy(&o.stdout).contains("OFFLINE"),
            "{args:?}"
        );
    }
}

/// Verifies: REQ-CLI-003/AC1
#[tokio::test]
async fn wrong_admin_token_exits_4() {
    let d = daemon().await;
    let other = common::ShortDir::new("cx");
    std::fs::create_dir_all(other.0.join("lazyllama")).unwrap();
    std::fs::write(other.0.join("lazyllama/admin.token"), "not-the-token").unwrap();
    let o = cli(&d.home.0, &other.0, &["status"]);
    assert_eq!(
        o.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Verifies: REQ-CLI-001/AC1, REQ-CLI-002/AC1
#[tokio::test]
async fn model_and_profile_lists() {
    let d = daemon().await;
    let m = on(&d, &["model", "list", "--json"]);
    assert_eq!(m.status.code(), Some(0));
    assert_eq!(json(&m)["data"][0]["id"], "A");
    let p = on(&d, &["profile", "list", "--json"]);
    assert_eq!(p.status.code(), Some(0));
    assert_eq!(json(&p)[0]["id"], "A");
    let text = String::from_utf8_lossy(&on(&d, &["profile", "list"]).stdout).to_string();
    assert!(text.contains("A") && text.contains("a.gguf"), "{text}");
}

/// Verifies: REQ-CFG-006/AC2
///
/// The managed rig's profile `A` names a model file that does not exist.
#[tokio::test]
async fn status_and_profile_list_show_an_unavailable_profile() {
    let m = start_managed("", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let status = String::from_utf8_lossy(&on(&m.d, &["status"]).stdout).to_string();
    assert!(
        status.contains("unavailable: A MODEL_NOT_FOUND: "),
        "{status}"
    );
    let list = String::from_utf8_lossy(&on(&m.d, &["profile", "list"]).stdout).to_string();
    let after_row = list.split_once("a.gguf").map_or("", |(_, rest)| rest);
    assert!(
        after_row.contains("unavailable: MODEL_NOT_FOUND: "),
        "{list}"
    );
    let json_list = on(&m.d, &["profile", "list", "--json"]);
    assert_eq!(json(&json_list)[0]["id"], "A");
}

/// Verifies: REQ-CLI-001/AC1, REQ-CLI-004/AC2
#[tokio::test]
async fn process_list_term_and_kill() {
    let d = daemon().await;
    let mut victim = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let pid = victim.id().to_string();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let l = on(&d, &["process", "list", "--json"]);
        assert_eq!(l.status.code(), Some(0));
        if json(&l)
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["pid"].as_u64() == Some(u64::from(victim.id())))
        {
            break;
        }
        assert!(Instant::now() < end, "sleep never listed");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let k = on(&d, &["process", "kill", &pid]);
    assert_eq!(k.status.code(), Some(2), "kill needs --yes");
    assert!(
        victim.try_wait().unwrap().is_none(),
        "nothing was signalled"
    );
    let t = on(&d, &["process", "term", &pid]);
    assert_eq!(
        t.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&t.stderr)
    );
    let end = Instant::now() + Duration::from_secs(10);
    while victim.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "SIGTERM did not end the process");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Verifies: REQ-SVC-005/AC1, REQ-CLI-004/AC2
#[tokio::test]
async fn service_commands_drive_the_managed_runtime() {
    let m = start_managed("", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let end = Instant::now() + Duration::from_secs(10);
    while live_with_marker(&m.marker).len() < 2 {
        assert!(Instant::now() < end, "runtime never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let s = on(&m.d, &["service", "stop"]);
    assert_eq!(s.status.code(), Some(2), "stop needs --yes");
    let s = on(&m.d, &["service", "stop", "--yes"]);
    assert_eq!(
        s.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&s.stderr)
    );
    assert!(
        live_with_marker(&m.marker).is_empty(),
        "runtime still running"
    );
    let s = on(&m.d, &["service", "start", "--json"]);
    assert_eq!(
        s.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&s.stderr)
    );
    assert_eq!(json(&s)["mode"], "managed");
    assert!(
        !live_with_marker(&m.marker).is_empty(),
        "runtime not started again"
    );
}

/// Verifies: REQ-CLI-005/AC1
#[tokio::test]
async fn no_color_when_not_a_tty() {
    let d = daemon().await;
    for args in [&["status"][..], &["profile", "list"][..]] {
        let o = on(&d, args);
        assert!(!o.stdout.contains(&0x1b), "{args:?} printed an escape code");
    }
}

/// Verifies: REQ-CLI-004/AC1
#[test]
fn destructive_commands_never_prompt() {
    let home = common::ShortDir::new("ph");
    let run = common::ShortDir::new("pr");
    for args in [&["service", "stop"][..], &["process", "kill", "1"][..]] {
        let t = Instant::now();
        let o = assert_cmd::Command::cargo_bin("lazyllama")
            .unwrap()
            .args(args)
            .env("HOME", &home.0)
            .env("XDG_RUNTIME_DIR", &run.0)
            .write_stdin("y\n")
            .timeout(Duration::from_secs(5))
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(2), "{args:?}: refused, not asked");
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "{args:?} waited for input"
        );
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            !all.contains("[y/N]") && !all.contains('?'),
            "{args:?} printed a prompt: {all}"
        );
    }
}

/// Verifies: REQ-CLI-003/AC1, REQ-DMN-007/AC2
#[test]
fn a_wedged_daemon_is_reported_offline_not_waited_on_forever() {
    let home = common::ShortDir::new("wh");
    let run = common::ShortDir::new("wr");
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap(); // accepts, never answers
    let port = silent.local_addr().unwrap().port();
    std::fs::create_dir_all(home.0.join(".config/lazyllama")).unwrap();
    std::fs::write(
        home.0.join(".config/lazyllama/config.toml"),
        format!("control_port = {port}\n"),
    )
    .unwrap();
    let t = Instant::now();
    let o = cli(&home.0, &run.0, &["status"]);
    assert!(
        t.elapsed() < Duration::from_secs(20),
        "took {:?}",
        t.elapsed()
    );
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    drop(silent);
}
