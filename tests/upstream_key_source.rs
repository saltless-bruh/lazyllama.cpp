//! `upstream.api_key_env` and `upstream.api_key_file` (REQ-SEC-003/AC1, AC2): the real daemon
//! in external mode, in front of the fake router that refuses every request without the key.
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod common;

use common::runtime_rig::fake_nvidia_smi;
use common::{DaemonProc, ShortDir, free_control_port as free_port, wait_exit};
use fake_llama_server::{CrashMode, Recorder, Scenario, serve_on};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const SECRET: &str = "upstream-secret-9c1f";
const VAR: &str = "LAZYLLAMA_TEST_UPSTREAM_KEY";

/// A router on a port of its own that answers only with `SECRET`; it records what it answered.
async fn router() -> (u16, Recorder) {
    let port = free_port();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let mut s = Scenario::default()
        .with_model("A", false)
        .with_model("B", false)
        .with_chat_chunks(&["ok"]);
    s.api_key = Some(SECRET.into());
    let recorder = Recorder::default();
    let rec = recorder.clone();
    tokio::spawn(async move {
        let _ = serve_on(listener, s, rec, CrashMode::DropConnection).await;
    });
    (port, recorder)
}

struct Site {
    tools: ShortDir,
    control: u16,
    upstream: u16,
}

impl Site {
    fn new(upstream: u16) -> Self {
        let tools = fake_nvidia_smi(&[1000]);
        for name in ["systemctl", "journalctl", "sudo"] {
            let p = tools.0.join(name);
            std::fs::write(&p, "#!/bin/sh\necho loaded\nexec sleep 1\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Site {
            tools,
            control: free_port(),
            upstream,
        }
    }

    fn config(&self, upstream_keys: &str) -> String {
        format!(
            "schema_version = 2\n[daemon]\nport = {}\nservice_name = \"lazyllama-test-none\"\n\
             runtime_process_mode = \"external\"\n[security]\nrequire_auth = false\n\
             [upstream]\nport = {}\n{upstream_keys}\n\
             [runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/nowhere/llama-server\"\n\
             [profiles.A]\nruntime = \"r\"\nmodel = \"/nowhere/a.gguf\"\n\
             est_vram_gb = 0.1\nest_ram_gb = 0.1\n\
             [profiles.B]\nruntime = \"r\"\nmodel = \"/nowhere/b.gguf\"\n\
             est_vram_gb = 0.1\nest_ram_gb = 0.1\n",
            self.control, self.upstream
        )
    }

    fn start(&self, upstream_keys: &str, env: &[(&str, &str)]) -> DaemonProc {
        let path = format!(
            "{}:{}",
            self.tools.0.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut env = env.to_vec();
        env.push(("PATH", &path));
        DaemonProc::start_config(self.control, &self.config(upstream_keys), &env)
    }
}

async fn healthy(d: &DaemonProc) {
    let status = d.wait_healthz(Duration::from_secs(10)).await;
    assert_eq!(status, 200, "{}", d.log());
}

fn cli(d: &DaemonProc, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .args(args)
        .env("HOME", &d.home.0)
        .env("XDG_RUNTIME_DIR", &d.run.0)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove(VAR)
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// The requests that the router let through: it records none without the key.
fn answered(rec: &Recorder, path: &str) -> Vec<Value> {
    rec.of_kind("request")
        .into_iter()
        .filter(|e| e["path"] == path)
        .collect()
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn chat(d: &DaemonProc, model: &str) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(d.url("/v1/chat/completions"))
        .json(
            &json!({"model": model, "stream": true, "messages": [{"role":"user","content":"hi"}]}),
        )
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

/// No file under the daemon's home or runtime dir holds the key.
fn assert_not_written(dir: &Path) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            assert_not_written(&p);
        } else if p.is_file() {
            let body = std::fs::read(&p).unwrap();
            let found = String::from_utf8_lossy(&body).contains(SECRET);
            assert!(!found, "the key is in {}", p.display());
        }
    }
}

/// Every external-mode path that calls the router: the poller, ensure, the proxy and the
/// hot-swap. Nothing shows the key.
/// Verifies: REQ-SEC-003/AC1, REQ-SEC-006/AC1
#[tokio::test]
async fn the_key_of_an_env_variable_reaches_every_router_call_and_is_never_shown() {
    let (port, rec) = router().await;
    let site = Site::new(port);
    let d = site.start(&format!("api_key_env = \"{VAR}\""), &[(VAR, SECRET)]);
    healthy(&d).await;
    wait_for("the models poller", || {
        !answered(&rec, "/v1/models").is_empty()
    })
    .await;

    let (status, body) = chat(&d, "A").await;
    assert_eq!(status, 200, "{body}\n{}", d.log());
    assert!(body.contains("[DONE]"), "{body}");
    assert!(!answered(&rec, "/v1/chat/completions").is_empty());

    let admin = std::fs::read_to_string(d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let before = answered(&rec, "/v1/chat/completions").len();
    let r = reqwest::Client::new()
        .post(d.url("/admin/hotswap"))
        .bearer_auth(admin.trim())
        .json(&json!({"model": "B", "use_key": true}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    wait_for("the hot-swap's warm-up", || {
        answered(&rec, "/v1/chat/completions").len() > before
    })
    .await;

    for args in [
        &["config", "check"][..],
        &["config", "check", "--json"],
        &["status", "--json"],
        &["profile", "show", "A", "--json"],
    ] {
        let o = cli(&d, args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", text(&o));
        assert!(!text(&o).contains(SECRET), "{args:?} shows the key");
    }
    assert!(!d.log().contains(SECRET), "{}", d.log());
    assert_not_written(&d.home.0);
    assert_not_written(&d.run.0);
}

/// Verifies: REQ-SEC-003/AC1
#[tokio::test]
async fn the_key_of_a_private_file_reaches_the_router() {
    let (port, rec) = router().await;
    let site = Site::new(port);
    let file = site.tools.0.join("upstream.key");
    std::fs::write(&file, format!("{SECRET}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let d = site.start(&format!("api_key_file = \"{}\"", file.display()), &[]);
    healthy(&d).await;
    let (status, body) = chat(&d, "A").await;
    assert_eq!(status, 200, "{body}\n{}", d.log());
    assert!(!answered(&rec, "/v1/chat/completions").is_empty());
    assert!(!d.log().contains(SECRET), "{}", d.log());
}

/// Verifies: REQ-SEC-003/AC1, REQ-SEC-003/AC2
#[tokio::test]
async fn a_bad_key_source_stops_the_start_and_names_the_key() {
    let site = Site::new(free_port());
    let file = site.tools.0.join("open.key");
    std::fs::write(&file, SECRET).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let open = format!("api_key_file = \"{}\"", file.display());
    let both = format!("api_key_env = \"{VAR}\"\n{open}");
    let unset = format!("api_key_env = \"{VAR}\"");
    for (keys, env, named) in [
        (&unset, None, "upstream.api_key_env"),
        (&unset, Some(""), "upstream.api_key_env"),
        (&open, None, "upstream.api_key_file"),
        (&both, Some(SECRET), "upstream.api_key_env"),
    ] {
        let env: Vec<(&str, &str)> = env.map(|v| (VAR, v)).into_iter().collect();
        let mut d = site.start(keys, &env);
        let exit = wait_exit(&mut d.child, Duration::from_secs(10));
        let log = d.log();
        assert_eq!(exit.and_then(|s| s.code()), Some(2), "{keys}: {log}");
        assert!(
            log.contains("CONFIG_INVALID") && log.contains(named),
            "{log}"
        );
        assert!(!log.contains(SECRET), "{log}");
    }
}

/// Verifies: REQ-SEC-003/AC1, REQ-CFG-011/AC3
#[tokio::test]
async fn a_reload_keeps_the_running_key_and_lists_the_change() {
    let (port, _rec) = router().await;
    let site = Site::new(port);
    let d = site.start(
        &format!("api_key_env = \"{VAR}\""),
        &[(VAR, SECRET), ("LAZYLLAMA_TEST_OTHER_KEY", "another")],
    );
    healthy(&d).await;
    let write = |keys: &str| std::fs::write(d.config_path(), site.config(keys)).unwrap();

    write("api_key_env = \"LAZYLLAMA_TEST_OTHER_KEY\"");
    let o = cli(&d, &["config", "reload", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["pending_restart"], json!(["upstream.api_key_env"]), "{v}");
    let (status, body) = chat(&d, "A").await;
    assert_eq!(status, 200, "the running key is kept: {body}");

    write("api_key_env = \"LAZYLLAMA_TEST_NO_SUCH_KEY\"");
    let o = cli(&d, &["config", "reload"]);
    assert_eq!(o.status.code(), Some(2), "{}", text(&o));
    assert!(text(&o).contains("upstream.api_key_env"), "{}", text(&o));
}

/// Managed mode makes its own key: the source is not read, and one line says so.
/// Verifies: REQ-SEC-009/AC2
#[tokio::test]
async fn managed_mode_does_not_read_the_source_and_says_so_once() {
    let site = Site::new(free_port());
    let config = site
        .config(&format!("api_key_env = \"{VAR}\""))
        .replace("runtime_process_mode = \"external\"\n", "");
    let path = format!(
        "{}:{}",
        site.tools.0.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let d = DaemonProc::start_config(site.control, &config, &[("PATH", &path)]);
    healthy(&d).await;
    let o = cli(&d, &["config", "check"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let o = cli(&d, &["config", "reload"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let log = d.log();
    let notices = log
        .lines()
        .filter(|l| l.contains("is not used in managed mode"));
    // the notice is printed before the logger starts and again in the daemon's console log
    assert_eq!(
        notices.filter(|l| l.starts_with("lazyllama: ")).count(),
        1,
        "{log}"
    );
}

/// The hint of the refused migration, followed step by step, ends in a daemon that serves a
/// chat through the keyed router.
/// Verifies: REQ-SEC-003/AC1, REQ-SEC-003/AC4, REQ-CFG-010/AC1
#[tokio::test]
async fn the_migrate_hint_for_infer_bearer_is_a_procedure_that_works() {
    let (port, rec) = router().await;
    let site = Site::new(port);
    let dir = ShortDir::new("m");
    let file = dir.0.join("config.toml");
    let v1 = format!(
        "control_port = {}\nport = {port}\nservice_name = \"lazyllama-test-none\"\n\
         llama_server = \"/nowhere/llama-server\"\nruntime_process_mode = \"external\"\n\
         infer_bearer = \"{SECRET}\"\n\
         [profiles.A]\nmodel = \"/nowhere/a.gguf\"\nest_vram_gb = 0.1\nest_ram_gb = 0.1\n",
        site.control
    );
    std::fs::write(&file, &v1).unwrap();
    let migrate = || {
        Command::new(env!("CARGO_BIN_EXE_lazyllama"))
            .args(["config", "migrate", "--config"])
            .arg(&file)
            .env_remove(VAR)
            .output()
            .unwrap()
    };
    let refused = migrate();
    assert_eq!(refused.status.code(), Some(2), "{}", text(&refused));
    let hint = text(&refused);
    let mut at = 0;
    for step in [
        "remove `infer_bearer`",
        "run `config migrate`",
        "`upstream.api_key_env`",
        "restart",
    ] {
        at += hint[at..]
            .find(step)
            .unwrap_or_else(|| panic!("{step}: {hint}"));
    }

    std::fs::write(
        &file,
        v1.replace(&format!("infer_bearer = \"{SECRET}\"\n"), ""),
    )
    .unwrap();
    let done = migrate();
    assert_eq!(done.status.code(), Some(0), "{}", text(&done));
    let v2 = std::fs::read_to_string(&file).unwrap();
    assert!(v2.contains("[upstream]\n"), "{v2}");
    let v2 = v2.replace(
        "[upstream]\n",
        &format!("[upstream]\napi_key_env = \"{VAR}\"\n"),
    );

    let path = format!(
        "{}:{}",
        site.tools.0.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let d = DaemonProc::start_config(site.control, &v2, &[("PATH", &path), (VAR, SECRET)]);
    healthy(&d).await;
    let (status, body) = chat(&d, "A").await;
    assert_eq!(status, 200, "{body}\n{}", d.log());
    assert!(!answered(&rec, "/v1/chat/completions").is_empty());
}
