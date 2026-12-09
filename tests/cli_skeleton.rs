#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.1: the subcommand tree, `config check`, exit codes and `--json` (black-box, real binary).
use assert_cmd::Command;
use std::path::PathBuf;

fn config_file(dir: &tempfile::TempDir, text: &str) -> PathBuf {
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    path
}

fn saltnitor(dir: &tempfile::TempDir) -> Command {
    let mut cmd = Command::cargo_bin("saltnitor").unwrap();
    cmd.env("HOME", dir.path())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_RUNTIME_DIR");
    cmd
}

/// Verifies: REQ-CFG-013/AC1
#[test]
fn config_check_valid_exits_0_and_redacts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(
        &dir,
        "control_token = \"s3cret-tok\"\ninfer_bearer = \"up-key-9\"\nport = 8081\n",
    );
    let out = saltnitor(&dir)
        .args(["config", "check", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("control_token"), "{stdout}");
    assert!(stdout.contains("***"), "{stdout}");
    assert!(
        stdout.contains("8081"),
        "effective values are printed: {stdout}"
    );
    assert!(
        !stdout.contains("s3cret-tok") && !stdout.contains("up-key-9"),
        "{stdout}"
    );
}

/// Verifies: REQ-CFG-013/AC1, REQ-CLI-003/AC1
#[test]
fn config_check_invalid_exits_2_with_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(&dir, "port = \"x\"\n");
    let out = saltnitor(&dir)
        .args(["config", "check", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    let location = format!("{}:1:", cfg.display());
    assert!(stderr.contains(&location), "want `{location}` in: {stderr}");
}

/// Verifies: REQ-CLI-001/AC2
#[test]
fn unbuilt_command_exits_1_not_available() {
    let dir = tempfile::tempdir().unwrap();
    let out = saltnitor(&dir).args(["bench", "run"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not available in this version"));
}

/// Verifies: REQ-CLI-002/AC1
#[test]
fn json_flag_prints_json_only() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(&dir, "control_token = \"s3cret-tok\"\n");
    let out = saltnitor(&dir)
        .args(["--json", "config", "check", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout is one JSON value");
    assert_eq!(v["valid"], true);
    assert_eq!(v["config"]["control_token"], "***");
}

/// Verifies: REQ-SVC-001/AC1, REQ-SVC-001/AC2
#[test]
fn managed_mode_without_llama_server_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config_file(&dir, "runtime_process_mode = \"managed\"\n");
    let out = saltnitor(&dir)
        .args(["config", "check", "--config"])
        .arg(&cfg)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("llama_server"), "{stderr}");
    let ok = config_file(&dir, "llama_server = \"/opt/llama-server\"\n");
    let out = saltnitor(&dir)
        .args(["config", "check", "--config"])
        .arg(&ok)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
}
