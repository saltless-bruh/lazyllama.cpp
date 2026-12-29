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
    let (helper_a, helper_b) = (free_control_port(), free_control_port());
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
    let d = DaemonProc::start_config(port, &base("/x/server-a", "1", helper_a, ""), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let r = Rig { d, upstream };

    // A changed setting that still uses its startup copy is pending, never "applied" silently.
    r.write(&base(
        "/x/server-a",
        "1",
        helper_a,
        "allow_query_token = true\n",
    ));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["pending_restart"],
        serde_json::json!(["daemon.allow_query_token"]),
        "{body}"
    );

    // Restart-bound changes: the runtime server and env, a helper port.
    r.write(&base(
        "/x/server-b",
        "2",
        helper_b,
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
            "helpers.embed.port",
            "daemon.allow_query_token"
        ]
    );
    let c = r.config_status().await;
    assert_eq!(
        c["pending_restart"], body["pending_restart"],
        "in status too"
    );
    assert_eq!(c["revision"], 2);
}

/// Verifies: REQ-CFG-011/AC3, REQ-CFG-014/AC1
///
/// A helper is read once, at the daemon start: each of its keys waits for a restart.
#[tokio::test]
async fn every_helper_key_is_pending_restart() {
    let (port, upstream) = (free_control_port(), free_control_port());
    let (embed, gone, added) = (
        free_control_port(),
        free_control_port(),
        free_control_port(),
    );
    let base = |helpers: &str| {
        format!(
            "{}[runtimes.main]\ntype = \"llama.cpp\"\nserver = \"/x/server\"\n\
             [runtimes.other]\ntype = \"llama.cpp\"\nserver = \"/x/other\"\n{helpers}",
            config(port, upstream, "", "default_runtime = \"main\"\n")
        )
    };
    let helper = |id: &str, role: &str, rt: &str, p: u16, rest: &str| {
        format!(
            "[helpers.{id}]\nrole = \"{role}\"\nruntime = \"{rt}\"\nmodel = \"/m/e.gguf\"\n\
             port = {p}\n{rest}\n"
        )
    };
    let start = format!(
        "{}{}",
        helper(
            "embed",
            "embedding",
            "main",
            embed,
            "threads = 2\nctx_size = 256"
        ),
        helper("gone", "rerank", "main", gone, "")
    );
    let d = DaemonProc::start_config(port, &base(&start), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let r = Rig { d, upstream };
    r.write(&base(&format!(
        "{}{}",
        helper(
            "embed",
            "rerank",
            "other",
            embed,
            "threads = 3\nctx_size = 512\nprocess_env = { X = \"1\" }"
        ),
        helper("added", "rerank", "main", added, "")
    )));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    let mut pending: Vec<&str> = body["pending_restart"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    pending.sort_unstable();
    assert_eq!(
        pending,
        [
            "helpers.added",
            "helpers.embed.ctx_size",
            "helpers.embed.process_env.X",
            "helpers.embed.role",
            "helpers.embed.runtime",
            "helpers.embed.threads",
            "helpers.gone",
        ]
    );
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
}

/// Verifies: REQ-CFG-011/AC2, REQ-CLI-001/AC1
#[tokio::test]
async fn cli_reload_with_an_invalid_file_reaches_the_daemon() {
    let r = rig(&["alpha"]).await;
    r.write("schema_version = 2\n[daemon]\nport = \"x\"\n");
    let bad = r.cli(&["config", "reload", "--json"]);
    assert_ne!(bad.status.code(), Some(0), "{bad:?}");
    assert_ne!(
        bad.status.code(),
        Some(3),
        "the daemon was reached: {bad:?}"
    );
    let v: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert!(v["error"].is_string(), "{v}");
    assert!(
        v["message"].as_str().unwrap().contains("daemon.port"),
        "the daemon's error text is printed: {v}"
    );
    let c = r.config_status().await;
    assert_eq!(c["revision"], 0, "the running config is untouched: {c}");
    assert!(
        c["last_error"].as_str().unwrap().contains("daemon.port"),
        "the daemon reports the error: {c}"
    );
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test]
async fn restart_bound_and_live_settings_are_told_apart() {
    let r = rig(&["alpha", "beta"]).await;
    // A key is live: not pending, and in effect at once.
    r.rewrite(&["alpha"], "", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["pending_restart"], serde_json::json!([]), "{body}");
    assert_eq!(r.status_with(BETA).await.0, 401);
    // The body limit is read once at startup: pending, in the response and in the status.
    r.rewrite(&["alpha"], "max_body_bytes = 1000\n", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["pending_restart"],
        serde_json::json!(["daemon.max_body_bytes"]),
        "{body}"
    );
    assert_eq!(
        r.config_status().await["pending_restart"],
        body["pending_restart"]
    );
    // Back to the startup value: nothing is pending any more.
    r.rewrite(&["alpha"], "", r.upstream);
    let (_, body) = r.reload().await;
    assert_eq!(body["pending_restart"], serde_json::json!([]), "{body}");
}

/// Verifies: REQ-SEC-002/AC1
#[tokio::test]
async fn v2_default_requires_a_credential_even_with_no_keys() {
    let r = rig(&[]).await;
    let none = reqwest::get(r.d.url("/v1/status")).await.unwrap();
    assert_eq!(none.status().as_u16(), 401, "fails closed, never open");
    let body: Value = none.json().await.unwrap();
    assert_eq!(body["error"]["code"], "AUTH_REQUIRED", "{body}");
    assert_eq!(r.status_with("guess").await.0, 401);
    assert_eq!(
        r.status_with(&r.admin()).await.0,
        200,
        "the admin token still works"
    );
}

/// Verifies: REQ-SEC-014/AC3, REQ-SEC-002/AC1
#[tokio::test]
async fn removing_the_last_key_does_not_open_access() {
    let r = rig(&["alpha"]).await;
    assert_eq!(r.status_with(ALPHA).await.0, 200);
    r.rewrite(&[], "", r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        r.status_with(ALPHA).await.0,
        401,
        "the removed key is refused"
    );
    assert_eq!(
        reqwest::get(r.d.url("/v1/status"))
            .await
            .unwrap()
            .status()
            .as_u16(),
        401,
        "and no credential is refused too"
    );
}

/// Verifies: REQ-CFG-011/AC3
///
/// A reload applies the estimates of a profile at once, also to `profile list`, so they are not
/// pending. A new runtime is pending until the daemon starts again.
#[tokio::test]
async fn live_profile_settings_are_listed_at_once_and_a_new_runtime_is_pending() {
    let (port, upstream) = (free_control_port(), free_control_port());
    let base = |vram: f64, extra: &str| {
        format!(
            "{}[runtimes.main]\ntype = \"llama.cpp\"\nserver = \"/x/server\"\n\
             [profiles.p]\nruntime = \"main\"\nmodel = \"/m/p.gguf\"\nest_vram_gb = {vram:?}\n\
             est_ram_gb = 1.0\n{extra}",
            config(port, upstream, "", "default_runtime = \"main\"\n")
        )
    };
    let d = DaemonProc::start_config(port, &base(2.0, ""), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let r = Rig { d, upstream };
    r.write(&base(
        5.0,
        "[runtimes.extra]\ntype = \"llama.cpp\"\nserver = \"/x/extra\"\n",
    ));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        body["pending_restart"],
        serde_json::json!(["runtimes.extra"]),
        "{body}"
    );
    let out = r.cli(&["profile", "list", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows[0]["est_vram_gb"], 5.0, "{rows}");
}

/// Verifies: REQ-CFG-011/AC3
///
/// In external mode a reload gives the daemon a new runtime at once, and the daemon starts no
/// runtime: neither it nor the start settings of a runtime wait for a restart.
#[tokio::test]
async fn external_mode_lists_no_runtime_start_setting() {
    let (port, upstream) = (free_control_port(), free_control_port());
    let base = |main: &str, extra: &str| {
        format!(
            "{}[runtimes.main]\ntype = \"llama.cpp\"\nserver = \"/x/server\"\n{main}{extra}",
            config(
                port,
                upstream,
                "",
                "default_runtime = \"main\"\nruntime_process_mode = \"external\"\n"
            )
        )
    };
    let d = DaemonProc::start_config(port, &base("", ""), &ENV);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let r = Rig { d, upstream };
    let changed = base(
        "preset_globals = { threads = \"3\" }\ncapability_overrides = { rerank = true }\n\
         env = { A = \"1\" }\n",
        "[runtimes.extra]\ntype = \"llama.cpp\"\nserver = \"/x/extra\"\n",
    );
    r.write(&changed.replace("/x/server\"", "/x/server-b\""));
    let (code, body) = r.reload().await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["pending_restart"], serde_json::json!([]), "{body}");
    assert_eq!(
        r.config_status().await["pending_restart"],
        body["pending_restart"]
    );
}

/// Verifies: REQ-CFG-011/AC2, REQ-SEC-003/AC3
///
/// A reload that brings a literal secret is refused whole: the running config stays, and the
/// log, the answer and status say which key, never the value.
#[tokio::test]
async fn a_reload_with_a_literal_secret_keeps_the_running_config() {
    let r = rig(&["alpha"]).await;
    let secret = "[runtimes.x]\ntype = \"llama.cpp\"\nserver = \"/s\"\nenv = { HF_TOKEN = \"hf_PLANTED\" }\n";
    r.rewrite(&["alpha"], secret, r.upstream);
    let (code, body) = r.reload().await;
    assert_eq!(code, 422, "{body}");
    let c = r.config_status().await;
    assert_eq!(c["revision"], 0, "{c}");
    for said in [body.to_string(), c.to_string(), r.d.log()] {
        assert!(said.contains("runtimes.x.env.HF_TOKEN"), "{said}");
        assert!(!said.contains("hf_PLANTED"), "{said}");
    }
}
