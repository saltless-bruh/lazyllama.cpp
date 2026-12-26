#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.11: external mode. The real daemon with a configured runtime binary and
//! `runtime_process_mode = "external"`, against fake `systemctl`, `journalctl`, `sudo` and
//! `nvidia-smi` on a test-only `PATH`. The configured binary is a script that logs every call
//! and then runs `fake-llama-server`, so what the daemon executed is read from that log.
mod common;

use common::runtime_rig::{all_procs, cmdline, fake_bin, fake_nvidia_smi};
use common::{DaemonProc, ShortDir, free_control_port as free_port};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const UNIT: &str = "lazyllama-test-none";

struct World {
    d: DaemonProc,
    /// The configured runtime binary, its call log, and the fake tools.
    server: PathBuf,
    calls: PathBuf,
    tool_log: PathBuf,
    upstream_port: u16,
    helper_ports: [u16; 2],
    _dirs: Vec<ShortDir>,
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

async fn world(with_runtime: bool, with_helpers: bool) -> World {
    let rt = ShortDir::new("x");
    let tools = fake_nvidia_smi(&[1000]);
    let calls = rt.0.join("calls.log");
    let tool_log = tools.0.join("tools.log");
    std::fs::write(&calls, "").unwrap();
    std::fs::write(&tool_log, "").unwrap();
    let fake = rt.0.join("fake-llama-server");
    std::fs::copy(fake_bin(), &fake).unwrap();
    let server = rt.0.join("llama-server");
    script(
        &server,
        &format!(
            "echo \"$*\" >> {}\nexec {} \"$@\"",
            calls.display(),
            fake.display()
        ),
    );
    let log = tool_log.display();
    script(
        &tools.0.join("systemctl"),
        &format!(
            "echo \"systemctl $*\" >> {log}\ncase \"$*\" in *show*) echo loaded;; esac\nexit 0"
        ),
    );
    script(
        &tools.0.join("journalctl"),
        &format!("echo \"journalctl $*\" >> {log}\nexec sleep 2"),
    );
    script(
        &tools.0.join("sudo"),
        &format!("echo \"sudo $*\" >> {log}\nexit 1"),
    );
    let (port, upstream_port) = (free_port(), free_port());
    let helper_ports = [free_port(), free_port()];
    let mut cfg = format!(
        "schema_version = 2\n[daemon]\nport = {port}\nservice_name = \"{UNIT}\"\n\
         runtime_process_mode = \"external\"\n[upstream]\nport = {upstream_port}\n\
         [security]\nrequire_auth = false\n"
    );
    if with_runtime {
        cfg.push_str(&format!(
            "[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"{}\"\n\
             [profiles.A]\nruntime = \"r\"\nmodel = \"/nowhere/a.gguf\"\n",
            server.display()
        ));
    }
    if with_helpers {
        for (id, role, p) in [
            ("embed", "embedding", helper_ports[0]),
            ("rank", "rerank", helper_ports[1]),
        ] {
            cfg.push_str(&format!(
                "[helpers.{id}]\nrole = \"{role}\"\nruntime = \"r\"\n\
                 model = \"/nowhere/{id}.gguf\"\nport = {p}\n"
            ));
        }
    }
    let path = format!(
        "{}:{}",
        tools.0.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let d = DaemonProc::start_config(port, &cfg, &[("PATH", &path)]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    World {
        d,
        server,
        calls,
        tool_log,
        upstream_port,
        helper_ports,
        _dirs: vec![rt, tools],
    }
}

impl World {
    fn cli(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lazyllama"))
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", &self.d.run.0)
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    }

    fn cli_json(&self, args: &[&str]) -> Value {
        let o = self.cli(args);
        assert_eq!(
            o.status.code(),
            Some(0),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    }

    async fn status(&self) -> Value {
        reqwest::get(self.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn admin_post(&self, path: &str, body: Value) -> u16 {
        let token = std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token"));
        reqwest::Client::new()
            .post(self.d.url(path))
            .bearer_auth(token.unwrap().trim())
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.calls).unwrap();
        text.lines().map(String::from).collect()
    }

    /// No runtime tree: no guard of this daemon, and nothing listens on the runtime ports.
    fn assert_nothing_spawned(&self) {
        let daemon = self.d.pid();
        let ours: Vec<String> = all_procs()
            .into_iter()
            .filter(|p| !p.zombie)
            .map(|p| (p.ppid, cmdline(p.pid)))
            .filter(|(ppid, c)| {
                (c.contains("runtime-guard") && c.contains(&format!("--parent {daemon}")))
                    || (*ppid == daemon && c.contains("llama-server"))
            })
            .map(|(_, c)| c)
            .collect();
        assert_eq!(ours, Vec::<String>::new(), "{}", self.d.log());
        for port in [
            self.upstream_port,
            self.helper_ports[0],
            self.helper_ports[1],
        ] {
            assert!(
                std::net::TcpStream::connect(("127.0.0.1", port)).is_err(),
                "something listens on {port}"
            );
        }
    }
}

fn hex_of(file: &Path) -> String {
    let bytes = std::fs::read(file).unwrap();
    Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Verifies: REQ-RT-019/AC1, REQ-SVC-003/AC1
#[tokio::test]
async fn external_mode_spawns_nothing() {
    let w = world(true, false).await;
    // long enough for a start task to have run the binary
    tokio::time::sleep(Duration::from_millis(500)).await;
    w.assert_nothing_spawned();
    w.status().await;
    assert_eq!(
        w.calls(),
        Vec::<String>::new(),
        "neither the start nor the status may run the binary"
    );
    for verb in ["start", "stop", "restart"] {
        let path = format!("/admin/runtime/{verb}");
        assert_eq!(w.admin_post(&path, json!({})).await, 200, "{}", w.d.log());
    }
    let tools = std::fs::read_to_string(&w.tool_log).unwrap();
    for verb in ["start", "stop", "restart"] {
        let want = format!("systemctl --user {verb} {UNIT}");
        assert!(tools.lines().any(|l| l == want), "no {want:?} in:\n{tools}");
    }
    assert!(
        !tools.contains("sudo "),
        "a user unit needs no sudo:\n{tools}"
    );
    w.cli_json(&["runtime", "list", "--json"]);
    assert_eq!(w.calls(), ["--help", "--version"], "only the bounded probe");
    w.cli_json(&["runtime", "list", "--json"]);
    assert_eq!(w.calls(), ["--help", "--version"], "the facts are cached");
    w.assert_nothing_spawned();
}

/// Verifies: REQ-RT-019/AC2
#[tokio::test]
async fn switching_and_env_control_report_unavailable() {
    let w = world(true, false).await;
    for args in [
        &["runtime", "use", "r", "--json"][..],
        &["profile", "apply", "A", "--json"][..],
    ] {
        let o = w.cli(args);
        assert_eq!(o.status.code(), Some(5), "{args:?}");
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["error"], "ENDPOINT_NOT_SUPPORTED", "{v}");
        assert!(
            v["message"].as_str().unwrap().contains("external mode"),
            "{v}"
        );
    }
    let status = w.status().await;
    let list = w.cli_json(&["runtime", "list", "--json"]);
    for report in [&status, &list] {
        let rows = report["unavailable_features"]
            .as_array()
            .unwrap_or_else(|| panic!("no unavailable_features in {report}"));
        let features: Vec<&str> = rows
            .iter()
            .map(|r| r["feature"].as_str().unwrap())
            .collect();
        assert_eq!(
            features,
            [
                "runtime_switching",
                "profile_apply",
                "env_control",
                "pid_ownership"
            ]
        );
        for r in rows {
            assert!(
                r["reason"].as_str().unwrap().contains("external mode"),
                "{r}"
            );
        }
    }
    for cmd in [&["status"][..], &["runtime", "list"][..]] {
        let o = w.cli(cmd);
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(
            text.contains("runtime_switching") && text.contains("external mode"),
            "{cmd:?}: {text}"
        );
    }
    w.assert_nothing_spawned();
}

/// Verifies: REQ-RT-019/AC1
#[tokio::test]
async fn external_mode_fingerprints_configured_binary() {
    let w = world(true, false).await;
    let list = w.cli_json(&["runtime", "list", "--json"]);
    assert!(
        list["active"].is_null(),
        "what the unit runs is not known: {list}"
    );
    let row = &list["runtimes"][0];
    assert_eq!(row["id"], "r", "{list}");
    assert!(row["active"].is_null(), "{row}");
    assert_eq!(row["available"], true, "{row}");
    assert_eq!(
        row["fingerprint"]["binary_sha256"],
        json!(hex_of(&w.server)),
        "{row}"
    );
    assert!(
        row["capabilities"]
            .as_object()
            .is_some_and(|c| !c.is_empty()),
        "{row}"
    );
    assert!(
        list["note"].as_str().unwrap().contains("configured"),
        "{list}"
    );
    // the crash record carries the same fingerprint, and says what it is of (REQ-RT-007)
    let body = json!({ "content": "dump", "timestamp": "20261225_000000" });
    assert_eq!(w.admin_post("/admin/crash-dump", body).await, 200);
    let file = w.d.home.0.join("lazyllama_crash_20261225_000000.txt");
    let end = Instant::now() + Duration::from_secs(10);
    let dump = loop {
        match std::fs::read_to_string(&file) {
            Ok(t) if t.contains("RUNTIME FINGERPRINT") => break t,
            _ if Instant::now() > end => panic!("no crash dump: {}", w.d.log()),
            _ => tokio::time::sleep(Duration::from_millis(25)).await,
        }
    };
    assert!(dump.contains(&hex_of(&w.server)), "{dump}");
    assert!(dump.contains("may run another"), "{dump}");
}

/// Verifies: REQ-RT-019/AC1
#[tokio::test]
async fn external_mode_without_a_binary_reports_null_with_a_reason() {
    let w = world(false, false).await;
    let list = w.cli_json(&["runtime", "list", "--json"]);
    assert_eq!(list["runtimes"], json!([]), "{list}");
    assert!(
        list["fingerprint"].is_null() && list["capabilities"].is_null(),
        "{list}"
    );
    let why = list["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("no reason: {list}"));
    assert!(why.contains("no runtime binary is configured"), "{why}");
    let text = String::from_utf8_lossy(&w.cli(&["runtime", "list"]).stdout).into_owned();
    assert!(text.contains("no runtime binary is configured"), "{text}");
}

/// Verifies: REQ-RT-019/AC1
#[tokio::test]
async fn helpers_unavailable_in_external_mode() {
    let w = world(true, true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let status = w.status().await;
    for (id, role, port) in [
        ("embed", "embedding", w.helper_ports[0]),
        ("rank", "rerank", w.helper_ports[1]),
    ] {
        let h = &status["helpers"][id];
        assert_eq!(h["role"], role, "{status}");
        assert_eq!(h["state"], "unavailable", "{h}");
        assert_eq!(h["reason"], "unavailable: external mode", "{h}");
        assert!(h["pid"].is_null(), "{h}");
        assert_eq!(h["port"], port, "{h}");
    }
    assert_eq!(w.calls(), Vec::<String>::new(), "no helper may be started");
    w.assert_nothing_spawned();
    let text = String::from_utf8_lossy(&w.cli(&["status"]).stdout).into_owned();
    assert!(
        text.contains("embed") && text.contains("unavailable: external mode"),
        "{text}"
    );
}

/// Verifies: REQ-RT-019/AC1
///
/// The report is of the config as it is now: a reload adds a runtime to it.
#[tokio::test]
async fn external_mode_reports_a_reloaded_config() {
    let w = world(true, false).await;
    let mut cfg = std::fs::read_to_string(w.d.config_path()).unwrap();
    cfg = cfg.replace("[upstream]", "default_runtime = \"r\"\n[upstream]");
    cfg.push_str(&format!(
        "[runtimes.s]\ntype = \"llama.cpp\"\nserver = \"{}\"\n",
        w.server.display()
    ));
    std::fs::write(w.d.config_path(), cfg).unwrap();
    assert_eq!(w.admin_post("/admin/config/reload", json!({})).await, 200);
    let list = w.cli_json(&["runtime", "list", "--json"]);
    let ids: Vec<&str> = list["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["r", "s"], "{list}");
}
