#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! G3-fix-1: CLI output over pipes (`| head` over SSH) and `--json` purity on failures.
use assert_cmd::Command;
use std::path::PathBuf;

fn config_file(dir: &tempfile::TempDir, text: &str) -> PathBuf {
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    path
}

fn lazyllama(dir: &tempfile::TempDir) -> Command {
    let mut cmd = Command::cargo_bin("lazyllama").unwrap();
    cmd.env("HOME", dir.path())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_RUNTIME_DIR");
    cmd
}

fn unused_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Verifies: REQ-CLI-003/AC1
#[test]
fn a_reader_that_closes_the_pipe_does_not_panic_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(&dir, "port = 8081\n");
    // stdout is a pipe whose read end is already closed: every write fails with EPIPE.
    let script = r#"
import os, subprocess, sys
r, w = os.pipe(); os.close(r)
p = subprocess.run(sys.argv[1:], stdout=w, stderr=subprocess.PIPE)
sys.stderr.write(p.stderr.decode()); sys.exit(p.returncode)
"#;
    let out = std::process::Command::new("python3")
        .args([
            "-c",
            script,
            env!("CARGO_BIN_EXE_lazyllama"),
            "config",
            "check",
        ])
        .arg("--config")
        .arg(&cfg)
        .env("HOME", dir.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "stderr: {err}");
    assert_eq!(out.status.code(), Some(0), "stderr: {err}");
}

/// Verifies: REQ-CLI-003/AC1
#[test]
fn a_full_disk_on_stdout_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(&dir, "port = 8081\n");
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .args(["config", "check", "--config"])
        .arg(&cfg)
        .env("HOME", dir.path())
        .stdout(full)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "stderr: {err}");
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
}

/// Verifies: REQ-CLI-003/AC1, REQ-DMN-007/AC2
///
/// A daemon that accepts the connection and does not answer is unreachable, but it is there:
/// the message must not say that no daemon runs.
#[test]
fn a_daemon_that_accepts_and_does_not_answer_is_not_called_absent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lazyllama")).unwrap();
    let socket = dir.path().join("lazyllama/lazyllama.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for connection in listener.incoming() {
            held.push(connection);
        }
    });
    let cfg = config_file(&dir, &format!("control_port = {}\n", unused_port()));
    let out = lazyllama(&dir)
        .env("XDG_RUNTIME_DIR", dir.path())
        .args(["status", "--config"])
        .arg(&cfg)
        .timeout(std::time::Duration::from_secs(60))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{err}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "OFFLINE\n");
    let said = format!("unix:{} did not answer within 10 s", socket.display());
    assert!(err.contains(&said), "{err}");
    assert!(!err.contains("no daemon"), "{err}");
}

/// Verifies: REQ-CLI-002/AC1
#[test]
fn json_failures_print_json_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let offline = config_file(&dir, &format!("control_port = {}\n", unused_port()));
    let out = lazyllama(&dir)
        .args(["--json", "status", "--config"])
        .arg(&offline)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert_eq!(v["error"], "OFFLINE");
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let bad = config_file(&dir, "port = \"not a number\"\n");
    for args in [["--json", "config", "check"], ["--json", "status", "--"]] {
        let mut cmd = lazyllama(&dir);
        cmd.args(args.iter().filter(|a| **a != "--"));
        let out = cmd.arg("--config").arg(&bad).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let _: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: stdout is JSON"));
        assert!(
            out.stderr.is_empty(),
            "{args:?} stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
