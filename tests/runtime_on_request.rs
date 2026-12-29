#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.8: a default runtime with no router starts with `preload_profile`, else with the first
//! request for one of its served profiles (REQ-DMN-012/AC1). A real daemon and CLI against
//! `fake-llama-server`.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::fake_bin;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(rel)
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

struct World {
    d: DaemonProc,
    dir: ShortDir,
    upstream: u16,
}

/// A profile section of the routerless runtime `r1`.
fn profile(id: &str, extra: &str) -> String {
    format!(
        "[profiles.{id}]\nruntime = \"r1\"\nmodel = \"@DIR@/m.gguf\"\nctx_size = 1024\n\
         est_ram_gb = 0.1\n{extra}"
    )
}

fn served(id: &str) -> String {
    profile(id, "est_vram_gb = 0.1\n")
}

/// A daemon whose default runtime `r1` has no router; `r2` has one. `daemon` adds `[daemon]`
/// keys; `hold` keeps the upstream port held by the test.
async fn world(daemon: &str, profiles: &str) -> World {
    let dir = ShortDir::new("or");
    let help = std::fs::read_to_string(fixture("fake-a/help.txt")).unwrap();
    let single: String = help
        .lines()
        .filter(|l| !l.contains("--models-"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(dir.0.join("help.txt"), single).unwrap();
    std::fs::write(dir.0.join("m.gguf"), b"GGUF\0\0\0\0").unwrap();
    let scenario = dir.0.join("scenario.toml");
    std::fs::write(
        &scenario,
        "[[models]]\nid = \"S1\"\n\n[[models]]\nid = \"S2\"\n",
    )
    .unwrap();
    let env = |n: &str, help: PathBuf| {
        let rec = dir.0.join(format!("{n}.jsonl"));
        std::fs::write(&rec, "").unwrap();
        format!(
            "{{ FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {} }}",
            q(&scenario),
            q(&rec),
            q(&help),
            q(&fixture("fake-a/version.txt")),
        )
    };
    let (control, upstream) = (free_port(), free_port());
    let cfg = format!(
        "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"r1\"\n{daemon}\n\
         [security]\nrequire_auth = false\n\n[upstream]\nport = {upstream}\n\n\
         [oracle]\nreserve_vram_gb = 0.0\nreserve_ram_gb = 0.0\n\n\
         [runtimes.r1]\ntype = \"llama.cpp\"\nserver = {server}\nenv = {e1}\n\n\
         [runtimes.r2]\ntype = \"llama.cpp\"\nserver = {server}\nenv = {e2}\n\n\
         [profiles.X1]\nruntime = \"r2\"\nmodel = \"@DIR@/m.gguf\"\nctx_size = 1024\n\
         est_vram_gb = 0.1\nest_ram_gb = 0.1\n\n{profiles}",
        server = q(fake_bin()),
        e1 = env("r1", dir.0.join("help.txt")),
        e2 = env("r2", fixture("fake-a/help.txt")),
    )
    .replace("@DIR@", &dir.0.display().to_string());
    let d = DaemonProc::start_config(control, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    World { d, dir, upstream }
}

impl World {
    fn starts(&self) -> usize {
        ["r1", "r2"]
            .iter()
            .map(|n| {
                std::fs::read_to_string(self.dir.0.join(format!("{n}.jsonl")))
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| l.contains("\"kind\":\"argv\""))
                    .count()
            })
            .sum()
    }

    async fn status(&self) -> Value {
        reqwest::get(self.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Poll the status until `ok` accepts it.
    async fn until(&self, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let s = self.status().await;
            if ok(&s) {
                return s;
            }
            assert!(Instant::now() < end, "never {what}: {s}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The daemon waits for its first request: said in the log, with nothing started.
    async fn waiting(&self) -> Value {
        let end = Instant::now() + Duration::from_secs(30);
        while !self.d.log().contains("starts with the first request") {
            assert!(Instant::now() < end, "never waiting:\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(self.starts(), 0, "{}", self.d.log());
        self.status().await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = reqwest::Client::new()
            .post(self.d.url(path))
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn chat(&self, model: &str) -> (u16, Value) {
        let body = json!({ "model": model, "messages": [{"role": "user", "content": "hi"}] });
        self.post("/v1/chat/completions", body).await
    }

    async fn ensure(&self, profile: &str) -> (u16, Value) {
        self.post("/v1/ensure", json!({ "profile": profile })).await
    }

    fn cli(&self, args: &[&str]) -> Output {
        let cfg = self.d.config_path();
        let mut full = vec!["--config", cfg.to_str().unwrap()];
        full.extend_from_slice(args);
        assert_cmd::Command::cargo_bin("lazyllama")
            .unwrap()
            .args(full)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", self.d.runtime_dir())
            .env_remove("XDG_CONFIG_HOME")
            .timeout(Duration::from_secs(120))
            .output()
            .unwrap()
    }
}

fn both(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Verifies: REQ-DMN-012/AC1, REQ-DMN-012/AC2
#[tokio::test(flavor = "multi_thread")]
async fn without_preload_the_first_chat_request_starts_the_runtime() {
    let w = world("", &served("S1")).await;
    let s = w.waiting().await;
    assert_eq!(s["daemon_state"], "READY", "waiting is no fault: {s}");
    assert_eq!(s["startup_residency"], "on_first_request", "{s}");
    let (code, v) = w.chat("S1").await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(w.starts(), 1);
    w.until("resident", |s| s["resident"]["profile"] == "S1")
        .await;
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_first_requests_cause_one_start() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    let (a, b, c) = tokio::join!(w.ensure("S1"), w.chat("S1"), w.ensure("S1"));
    assert_eq!((a.0, b.0, c.0), (200, 200, 200), "{a:?} {b:?} {c:?}");
    assert_eq!(w.starts(), 1, "{}", w.d.log());
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn the_ensure_stream_starts_the_runtime_too() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    let r = reqwest::get(w.d.url("/v1/ensure/stream?profile=S1"))
        .await
        .unwrap();
    let body = r.text().await.unwrap();
    assert!(body.contains("\"stage\":\"done\""), "{body}");
    assert_eq!(w.starts(), 1);
}

/// Verifies: REQ-DMN-012/AC1, REQ-DMN-012/AC2
#[tokio::test(flavor = "multi_thread")]
async fn preload_starts_the_runtime_with_that_profile() {
    let both_served = format!("{}{}", served("S1"), served("S2"));
    let w = world("preload_profile = \"S2\"\n", &both_served).await;
    w.until("preloaded", |s| {
        s["startup_residency"] == "preloaded" && s["resident"]["profile"] == "S2"
    })
    .await;
    assert_eq!(w.starts(), 1);
}

/// Verifies: REQ-DMN-012/AC2
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_preload_start_is_reported_as_a_failed_preload() {
    let huge = profile("S1", "est_vram_gb = 4000.0\n");
    let w = world("preload_profile = \"S1\"\n", &huge).await;
    let s = w
        .until("failed", |s| s["startup_residency"] == "preload_failed")
        .await;
    let why = s["startup_residency_reason"].as_str().unwrap();
    assert!(why.contains("ORACLE_REJECTED"), "{why}");
    assert_eq!(w.starts(), 0, "the oracle decides before the start");
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_request_never_starts_a_stopped_runtime() {
    for verb in ["stop", "emergency-stop"] {
        let w = world("", &served("S1")).await;
        w.waiting().await;
        let token = std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/admin.token"));
        let r = reqwest::Client::new()
            .post(w.d.url(&format!("/admin/runtime/{verb}")))
            .bearer_auth(token.unwrap().trim())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200, "{verb}: {}", w.d.log());
        let (code, v) = w.chat("S1").await;
        assert_ne!(code, 200, "{verb}: {v}");
        assert_eq!(w.starts(), 0, "{verb}: {}", w.d.log());
    }
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_another_runtime_or_an_unserved_profile_starts_nothing() {
    let profiles = format!(
        "{}{}",
        served("S1"),
        profile("S2", "est_vram_gb = 0.1\nserve = false\n")
    );
    let w = world("", &profiles).await;
    w.waiting().await;
    let (code, v) = w.ensure("X1").await;
    assert_ne!(code, 200, "{v}");
    assert!(v.to_string().contains("does not change the runtime"), "{v}");
    assert_ne!(w.ensure("S2").await.0, 200);
    assert_eq!(w.starts(), 0, "{}", w.d.log());
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_for_a_request_says_why() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    let held = std::net::TcpListener::bind(("127.0.0.1", w.upstream)).unwrap();
    let (code, v) = w.chat("S1").await;
    drop(held);
    assert_ne!(code, 200, "{v}");
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED", "{v}");
    assert!(v.to_string().contains(&w.upstream.to_string()), "{v}");
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_service_start_uses_the_only_served_profile() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    let o = w.cli(&["service", "start"]);
    assert!(o.status.success(), "{}\n{}", both(&o), w.d.log());
    w.until("healthy", |s| s["runtime"]["health"] == "healthy")
        .await;
    assert_eq!(w.starts(), 1);
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_start_with_no_clear_profile_is_still_refused() {
    let two = format!("{}{}", served("S1"), served("S2"));
    let w = world("", &two).await;
    w.waiting().await;
    let o = w.cli(&["service", "start"]);
    assert!(!o.status.success(), "{}", both(&o));
    assert!(both(&o).contains("no router"), "{}", both(&o));
    assert_eq!(w.starts(), 0);
    // nothing was started or stopped: a request still starts it
    assert_eq!(w.status().await["daemon_state"], "READY");
    assert_eq!(w.chat("S2").await.0, 200, "{}", w.d.log());
}

/// Verifies: REQ-RT-010/AC1
#[tokio::test(flavor = "multi_thread")]
async fn runtime_use_of_a_routerless_runtime_picks_its_profile() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    let o = w.cli(&["runtime", "use", "r2", "--json"]);
    assert!(o.status.success(), "{}\n{}", both(&o), w.d.log());
    let o = w.cli(&["runtime", "use", "r1", "--json"]);
    assert!(o.status.success(), "{}\n{}", both(&o), w.d.log());
    w.until("healthy", |s| s["runtime"]["health"] == "healthy")
        .await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
}
