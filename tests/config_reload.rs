#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.2: live config reload through SIGHUP, `POST /admin/config/reload` and `config reload`,
//! on a real daemon with a throw-away HOME and runtime dir.
mod common;

use common::{DaemonProc, free_control_port};
use serde_json::Value;
use std::time::{Duration, Instant};

const ALPHA: &str = "alpha-secret-0123456789";
const BETA: &str = "beta-secret-0123456789";
const ENV: [(&str, &str); 2] = [("KEY_ALPHA", ALPHA), ("KEY_BETA", BETA)];

struct Rig {
    d: DaemonProc,
    upstream: u16,
}

fn keys(which: &[&str]) -> String {
    which
        .iter()
        .map(|w| {
            format!(
                "[[security.keys]]\nlabel = \"{w}\"\nscope = \"inference\"\nenv = \"KEY_{}\"\n",
                w.to_uppercase()
            )
        })
        .collect()
}

fn config(daemon: u16, upstream: u16, keys: &str, extra: &str) -> String {
    format!(
        "schema_version = 2\n[daemon]\nport = {daemon}\nservice_name = \"lazyllama-test-none\"\n\
         {extra}\n[upstream]\nport = {upstream}\n[security]\n{keys}"
    )
}

async fn rig(keys_in: &[&str]) -> Rig {
    let (port, upstream) = (free_control_port(), free_control_port());
    let d = DaemonProc::start_config(port, &config(port, upstream, &keys(keys_in), ""), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    Rig { d, upstream }
}

impl Rig {
    fn admin(&self) -> String {
        std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token"))
            .unwrap()
            .trim()
            .to_string()
    }

    fn write(&self, text: &str) {
        std::fs::write(self.d.config_path(), text).unwrap();
    }

    fn rewrite(&self, keys_in: &[&str], extra: &str, upstream: u16) {
        self.write(&config(
            self.d.control_port,
            upstream,
            &keys(keys_in),
            extra,
        ));
    }

    async fn reload(&self) -> (u16, Value) {
        let r = reqwest::Client::new()
            .post(self.d.url("/admin/config/reload"))
            .bearer_auth(self.admin())
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }

    async fn status_with(&self, bearer: &str) -> (u16, Value) {
        let r = reqwest::Client::new()
            .get(self.d.url("/v1/status"))
            .bearer_auth(bearer)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }

    async fn config_status(&self) -> Value {
        self.status_with(&self.admin()).await.1["config"].clone()
    }

    async fn revision_reaches(&self, n: u64) -> Value {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let c = self.config_status().await;
            if c["revision"] == n || Instant::now() > end {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn cli(&self, args: &[&str]) -> std::process::Output {
        std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", &self.d.run.0)
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    }
}

/// Verifies: REQ-CFG-011/AC1, REQ-CFG-011/AC2
#[tokio::test]
async fn invalid_reload_keeps_old_config_and_reports() {
    let r = rig(&["alpha"]).await;
    assert_eq!(r.config_status().await["revision"], 0);

    // An invalid file (bad type) and a file whose key secret is missing: both are refused whole.
    r.write(&format!(
        "schema_version = 2\n[daemon]\nport = \"not a port\"\n[upstream]\nport = {}\n",
        r.upstream
    ));
    let (code, body) = r.reload().await;
    assert_eq!(code, 422, "{body}");
    assert_eq!(body["error"]["code"], "CONFIG_INVALID", "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("daemon.port"), "names the key: {msg}");

    let c = r.config_status().await;
    assert_eq!(c["revision"], 0, "the running config is untouched");
    assert!(
        c["last_error"].as_str().unwrap().contains("daemon.port"),
        "status reports the error: {c}"
    );
    assert!(
        r.d.log().contains("config reload rejected"),
        "{}",
        r.d.log()
    );
    assert_eq!(r.status_with(ALPHA).await.0, 200, "the old keys still work");

    r.rewrite(&["alpha", "missing"], "", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 422, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("KEY_MISSING")
    );
    assert_eq!(r.config_status().await["revision"], 0);

    // A valid file applies and clears the error.
    r.rewrite(&["alpha"], "", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    let c = r.config_status().await;
    assert_eq!(c["revision"], 1);
    assert!(c["last_error"].is_null(), "{c}");
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn valid_reload_lists_pending_restart_items() {
    let (port, upstream) = (free_control_port(), free_control_port());
    let base = |server: &str, env: &str, helper_port: u16, extra: &str| {
        let helper = format!(
            "[helpers.embed]\nrole = \"embedding\"\nruntime = \"main\"\nmodel = \"/m/e.gguf\"\nport = {helper_port}\n"
        );
        format!(
            "{}[runtimes.main]\ntype = \"llama.cpp\"\nserver = \"{server}\"\nenv = {{ A = \"{env}\" }}\n{helper}",
            config(
                port,
                upstream,
                "",
                &format!("default_runtime = \"main\"\n{extra}")
            )
        )
    };
    let d = DaemonProc::start_config(port, &base("/x/server-a", "1", 18091, ""), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let r = Rig { d, upstream };

    // Live-only change: nothing pending.
    r.write(&base(
        "/x/server-a",
        "1",
        18091,
        "allow_query_token = true\n",
    ));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["pending_restart"], serde_json::json!([]), "{body}");

    // Restart-bound changes: the runtime server and env, a helper port.
    r.write(&base(
        "/x/server-b",
        "2",
        18092,
        "allow_query_token = true\n",
    ));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    let pending: Vec<&str> = body["pending_restart"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        pending,
        [
            "runtimes.main.server",
            "runtimes.main.env",
            "helpers.embed.port"
        ]
    );
    let c = r.config_status().await;
    assert_eq!(
        c["pending_restart"], body["pending_restart"],
        "in status too"
    );
    assert_eq!(c["revision"], 2);
}

/// Verifies: REQ-SEC-014/AC3
#[tokio::test]
async fn removed_key_is_rejected_after_reload() {
    let r = rig(&["alpha", "beta"]).await;
    assert_eq!(r.status_with(ALPHA).await.0, 200);
    assert_eq!(r.status_with(BETA).await.0, 200);
    assert_eq!(r.status_with("not-a-key").await.0, 401);

    r.rewrite(&["beta"], "", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(r.status_with(ALPHA).await.0, 401, "removed key is refused");
    assert_eq!(r.status_with(BETA).await.0, 200, "kept key still works");
}

/// Verifies: REQ-SEC-014/AC2
#[tokio::test]
async fn request_log_names_key_label() {
    let r = rig(&["alpha", "beta"]).await;
    assert_eq!(r.status_with(BETA).await.0, 200);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let log = r.d.log();
    assert!(
        log.lines()
            .any(|l| l.contains("GET /v1/status") && l.contains("client=beta")),
        "{log}"
    );
    assert!(!log.contains(BETA), "the secret is never logged");
}

/// Verifies: REQ-CFG-011/AC1, REQ-CLI-001/AC1
#[tokio::test]
async fn cli_reload_and_sighup_take_the_same_path() {
    let r = rig(&["alpha"]).await;
    r.rewrite(&["alpha", "beta"], "", r.upstream);
    let out = r.cli(&["config", "reload"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(r.config_status().await["revision"], 1);
    assert_eq!(r.status_with(BETA).await.0, 200, "CLI reload applied");

    r.rewrite(&["alpha"], "", r.upstream);
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(r.d.pid() as i32).unwrap(),
        rustix::process::Signal::HUP,
    )
    .unwrap();
    let c = r.revision_reaches(2).await;
    assert_eq!(c["revision"], 2, "SIGHUP bumps the same counter: {c}");
    assert_eq!(r.status_with(BETA).await.0, 401, "SIGHUP applied");
    assert!(r.d.log().contains("config reloaded"), "{}", r.d.log());

    // SIGHUP with an invalid file keeps the config and reports the error in the status.
    r.write("schema_version = 2\n[daemon]\nport = \"x\"\n");
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(r.d.pid() as i32).unwrap(),
        rustix::process::Signal::HUP,
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let c = loop {
        let c = r.config_status().await;
        if !c["last_error"].is_null() || Instant::now() > end {
            break c;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(c["revision"], 2, "{c}");
    assert!(
        c["last_error"].as_str().unwrap().contains("daemon.port"),
        "{c}"
    );
}

/// Verifies: REQ-CLI-001/AC1
#[tokio::test]
async fn cli_reload_prints_the_outcome_and_json() {
    let r = rig(&["alpha"]).await;
    let out = r.cli(&["config", "reload", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["revision"], 1);
    let human = r.cli(&["config", "reload"]);
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("config reloaded"),
        "{human:?}"
    );

    r.write("schema_version = 2\n[daemon]\nport = \"x\"\n");
    let bad = r.cli(&["config", "reload", "--json"]);
    assert_eq!(bad.status.code(), Some(2), "invalid config is exit 2");
    let v: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert!(v["error"].is_string() && v["message"].is_string(), "{v}");
}
