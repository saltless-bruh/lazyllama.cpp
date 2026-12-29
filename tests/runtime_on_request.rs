#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.8: a default runtime with no router starts with `preload_profile`, else with the first
//! request for one of its served profiles (REQ-DMN-012/AC1). A real daemon and CLI against
//! `fake-llama-server`.
mod common;
#[path = "runtime_on_request/stop_mark.rs"]
mod stop_mark;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::fake_bin;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lazyllama::daemon::paths::RuntimePaths;
use lazyllama::events::Event;
use lazyllama::tui::action::Action;
use lazyllama::tui::dispatch::{DispatchCtx, dispatch};
use lazyllama::tui::events::apply_event;
use lazyllama::tui::keys::route_key;
use lazyllama::tui::state::App;
use ratatui::{Terminal, backend::TestBackend};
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
    world_with(daemon, profiles, MODELS).await
}

const MODELS: &str = "[[models]]\nid = \"S1\"\n\n[[models]]\nid = \"S2\"\n";

/// `world` with the text of the fake's scenario.
async fn world_with(daemon: &str, profiles: &str, scenario_text: &str) -> World {
    world_of(daemon, profiles, scenario_text, Build::Single).await
}

/// What `r1` is.
#[derive(Clone, Copy, PartialEq)]
enum Build {
    /// No router.
    Single,
    /// No router, and its `--help` takes a while.
    SlowSingle,
    /// A router whose `--help` takes a while.
    SlowRouter,
    /// A router that records what it is asked.
    CountedRouter,
    /// No router; `r2`, the runtime to switch to, takes a while for its `--help`.
    SlowTarget,
}

/// The server that writes its first argument to `asked`, then is the fake.
fn counted_server(dir: &Path) -> PathBuf {
    script(
        dir,
        "counted-llama-server",
        &format!("echo \"$1\" >> {}", q(&dir.join("asked"))),
    )
}

/// A shell script that does `first`, then is the fake server.
fn script(dir: &Path, name: &str, first: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    let text = format!("#!/bin/sh\n{first}\nexec {} \"$@\"\n", q(fake_bin()));
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// The server of a slow build: it says that the probe runs, takes its time, then is the fake.
fn slow_server(dir: &Path) -> PathBuf {
    let first = format!(
        "case \"$1\" in --help) : > {}; sleep 1.5 ;; esac",
        q(&dir.join("probing"))
    );
    script(dir, "slow-llama-server", &first)
}

async fn world_of(daemon: &str, profiles: &str, scenario_text: &str, build: Build) -> World {
    let dir = ShortDir::new("or");
    let help = std::fs::read_to_string(fixture("fake-a/help.txt")).unwrap();
    let single: String = help
        .lines()
        .filter(|l| !l.contains("--models-"))
        .map(|l| format!("{l}\n"))
        .collect();
    let text = if matches!(build, Build::SlowRouter | Build::CountedRouter) {
        help
    } else {
        single
    };
    std::fs::write(dir.0.join("help.txt"), text).unwrap();
    let server = match build {
        Build::Single => fake_bin().to_path_buf(),
        Build::SlowSingle | Build::SlowRouter => slow_server(&dir.0),
        Build::CountedRouter => counted_server(&dir.0),
        Build::SlowTarget => fake_bin().to_path_buf(),
    };
    let second = match build {
        Build::SlowTarget => slow_server(&dir.0),
        _ => fake_bin().to_path_buf(),
    };
    std::fs::write(dir.0.join("m.gguf"), b"GGUF\0\0\0\0").unwrap();
    let scenario = dir.0.join("scenario.toml");
    std::fs::write(&scenario, scenario_text).unwrap();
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
         [runtimes.r2]\ntype = \"llama.cpp\"\nserver = {second}\nenv = {e2}\n\n\
         [profiles.X1]\nruntime = \"r2\"\nmodel = \"@DIR@/m.gguf\"\nctx_size = 1024\n\
         est_vram_gb = 0.1\nest_ram_gb = 0.1\n\n{profiles}",
        server = q(&server),
        second = q(&second),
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

// ───────────────────── one model per process ─────────────────────

impl World {
    /// The profile that each start of `r1` was given (`--alias`), in order.
    fn served_by(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.0.join("r1.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| v["kind"] == "argv")
            .map(|v| {
                let argv: Vec<String> = serde_json::from_value(v["argv"].clone()).unwrap();
                let at = argv.iter().position(|a| a == "--alias").unwrap();
                argv[at + 1].clone()
            })
            .collect()
    }

    async fn resident(&self) -> Value {
        self.status().await["resident"]["profile"].clone()
    }

    async fn admin(&self, path: &str, body: Value) -> u16 {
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
}

fn two_served() -> String {
    format!("{}{}", served("S1"), served("S2"))
}

/// Verifies: REQ-PROF-011/AC1, REQ-RT-020/AC1
///
/// A server with no router holds one model: a request for another profile restarts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_the_other_profile_restarts_the_runtime_with_it() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    for (model, by) in [
        ("S1", &["S1"][..]),
        ("S2", &["S1", "S2"]),
        ("S2", &["S1", "S2"]),
        ("S1", &["S1", "S2", "S1"]),
    ] {
        let (code, v) = w.chat(model).await;
        assert_eq!(code, 200, "{model}: {v}\n{}", w.d.log());
        assert_eq!(w.served_by(), by, "{model}");
        assert_eq!(w.resident().await, model);
    }
    assert_eq!(w.ensure("S2").await.0, 200);
    assert_eq!(w.served_by().last().unwrap(), "S2");
}

/// Verifies: REQ-PROF-011/AC1
///
/// What the server lists says nothing about the model it was started with.
#[tokio::test(flavor = "multi_thread")]
async fn a_listing_that_names_the_other_model_is_not_believed() {
    let listed = "[[models]]\nid = \"S1\"\nloaded = true\n\n\
                  [[models]]\nid = \"S2\"\nloaded = true\n";
    let w = world_with("", &two_served(), listed).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    assert_eq!(w.chat("S2").await.0, 200, "{}", w.d.log());
    assert_eq!(w.served_by(), ["S1", "S2"]);
    assert_eq!(w.resident().await, "S2");
}

/// Verifies: REQ-PROF-011/AC1, REQ-RT-020/AC1
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_requests_for_the_other_profile_cause_one_restart() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200);
    let (a, b, c) = tokio::join!(w.chat("S2"), w.ensure("S2"), w.chat("S2"));
    assert_eq!((a.0, b.0, c.0), (200, 200, 200), "{a:?} {b:?} {c:?}");
    assert_eq!(w.served_by(), ["S1", "S2"], "{}", w.d.log());
}

/// Verifies: REQ-RT-010/AC1, REQ-PROF-011/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_for_a_request_waits_for_the_stream_of_the_model_that_runs() {
    let gate = common::runtime_rig::Gate::new();
    let held = format!("{}\n{MODELS}", gate.scenario());
    let w = world_with("", &two_served(), &held).await;
    w.waiting().await;
    assert_eq!(w.ensure("S1").await.0, 200, "{}", w.d.log());
    let body = json!({ "model": "S1", "stream": true,
                       "messages": [{"role": "user", "content": "hi"}] });
    let mut stream = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    stream.chunk().await.unwrap().expect("the first chunk");
    let other = w.ensure("S2");
    tokio::pin!(other);
    let early = tokio::time::timeout(Duration::from_secs(2), &mut other).await;
    assert!(early.is_err(), "answered during the stream: {early:?}");
    assert_eq!(w.served_by(), ["S1"]);
    gate.release();
    while stream.chunk().await.unwrap().is_some() {}
    assert_eq!(other.await.0, 200, "{}", w.d.log());
    assert_eq!(w.served_by(), ["S1", "S2"]);
}

/// Verifies: REQ-PROF-011/AC1
///
/// Refused before the stop, or failed at the start: the request has its own error, never the
/// answer of the model that ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_or_failed_restart_never_answers_with_the_other_model() {
    let profiles = format!(
        "{}{}{}{}",
        served("S1"),
        profile("BIG", "est_vram_gb = 4000.0\n"),
        profile(
            "BAD",
            "est_vram_gb = 0.1\nextra_args = [\"--no-such-flag\"]\n"
        ),
        profile(
            "DIES",
            "est_vram_gb = 0.1\nprocess_env = { FAKE_SCENARIO = \"/no/such/file\" }\n"
        ),
    );
    let w = world("", &profiles).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    for (model, code) in [
        ("BIG", "ORACLE_REJECTED"),
        ("BAD", "RUNTIME_CAPABILITY_MISSING"),
    ] {
        let (status, v) = w.chat(model).await;
        assert_ne!(status, 200, "{model}: {v}");
        assert_eq!(v["error"]["code"], code, "{v}");
        assert_eq!(w.served_by(), ["S1"], "{model}: nothing was stopped");
        assert_eq!(w.resident().await, "S1", "{model}");
    }
    let (status, v) = w.chat("DIES").await;
    assert_ne!(status, 200, "{v}");
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED", "{v}");
    assert_ne!(w.resident().await, "S1", "S1 has ended");
}

/// Verifies: REQ-PROF-011/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_the_other_profile_does_not_start_a_stopped_runtime() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    assert!(w.cli(&["service", "stop", "--yes"]).status.success());
    assert_ne!(w.chat("S2").await.0, 200);
    assert_eq!(w.served_by(), ["S1"]);
}

/// Verifies: REQ-RT-010/AC1
///
/// `profile apply` gives the profile it names.
#[tokio::test(flavor = "multi_thread")]
async fn profile_apply_on_a_routerless_runtime_gives_that_profile() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    let o = w.cli(&["profile", "apply", "S2", "--json"]);
    assert!(o.status.success(), "{}\n{}", both(&o), w.d.log());
    w.until("S2", |s| s["resident"]["profile"] == "S2").await;
    assert_eq!(w.served_by(), ["S1", "S2"]);
    assert_eq!(w.chat("S2").await.0, 200);
    assert_eq!(w.served_by(), ["S1", "S2"]);
}

/// Verifies: REQ-RT-020/AC1
///
/// The hot-swap asks a router to load a model. With no router it must not report one that the
/// process does not hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_hot_swap_on_a_routerless_runtime_never_claims_another_model() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    for model in ["S2", "S1"] {
        w.admin("/admin/hotswap", json!({ "model": model, "use_key": true }))
            .await;
    }
    let end = Instant::now() + Duration::from_secs(10);
    while !w.d.log().contains("[S1] is the model of this process") {
        assert!(Instant::now() < end, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let log = w.d.log();
    assert!(
        log.contains("has no router") && log.contains("profile apply S2"),
        "{log}"
    );
    assert!(!log.contains("[S2] resident"), "{log}");
    assert_eq!(w.resident().await, "S1");
    assert_eq!(w.served_by(), ["S1"]);
}

// ───────────────────── a stop wins ─────────────────────

impl World {
    /// Wait until the daemon asks the build for its help.
    async fn probing(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.dir.0.join("probing").exists() {
            assert!(Instant::now() < end, "never probed:\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Verifies: REQ-DMN-012/AC1
///
/// A stop or an emergency stop while the daemon still looks at its runtime at start-up.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_the_first_start_wins() {
    for build in [Build::SlowRouter, Build::SlowSingle] {
        for verb in ["stop", "emergency-stop"] {
            let w = world_of("", &served("S1"), MODELS, build).await;
            w.probing().await;
            let code = w
                .admin(&format!("/admin/runtime/{verb}"), Value::Null)
                .await;
            assert_eq!(code, 200, "{verb}: {}", w.d.log());
            // past the end of the probe, and of a start that would follow it
            tokio::time::sleep(Duration::from_secs(4)).await;
            assert_eq!(w.starts(), 0, "{verb}: {}", w.d.log());
            let s = w.status().await;
            assert_eq!(s["runtime"]["health"], "stopped", "{verb}: {s}");
            assert_eq!(s["daemon_state"], "DEGRADED", "{verb}: {s}");
            let asked = tokio::time::timeout(Duration::from_secs(5), w.chat("S1"));
            assert_ne!(asked.await.expect("an answer at once").0, 200);
            assert_eq!(w.starts(), 0, "{verb}: {}", w.d.log());
        }
    }
}

/// Verifies: REQ-DMN-012/AC1, REQ-DMN-012/AC2
///
/// After a stop nothing says that a request will start the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_waiting_daemon_says_that_it_is_stopped() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    assert!(w.cli(&["service", "stop", "--yes"]).status.success());
    let s = w.status().await;
    assert_eq!(s["daemon_state"], "DEGRADED", "{s}");
    assert_eq!(s["runtime"]["health"], "stopped", "{s}");
}

/// Verifies: REQ-DMN-012/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_service_restart_keeps_the_wait() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    let o = w.cli(&["service", "restart"]);
    assert!(!o.status.success(), "{}", both(&o));
    assert!(both(&o).contains("no router"), "{}", both(&o));
    assert_eq!(w.status().await["daemon_state"], "READY");
    assert_eq!(w.chat("S2").await.0, 200, "{}", w.d.log());
}

/// Verifies: REQ-RT-001/AC1
///
/// The start of the daemon probes a router runtime once: one `--help`, as `start_main` does.
#[tokio::test(flavor = "multi_thread")]
async fn the_start_of_the_daemon_probes_a_router_runtime_once() {
    let w = world_of("", &served("S1"), MODELS, Build::CountedRouter).await;
    w.until("healthy", |s| s["runtime"]["health"] == "healthy")
        .await;
    let asked = std::fs::read_to_string(w.dir.0.join("asked")).unwrap();
    let help = asked.lines().filter(|a| *a == "--help").count();
    assert_eq!(help, 1, "{asked}");
}

// ───────────────────── a stop during the preview of a change ─────────────────────

/// Verifies: REQ-DMN-012/AC1, REQ-RT-010/AC1
///
/// The command asks what it would do, then does it: a stop between the two wins.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_the_preview_of_a_change_wins() {
    for (command, stop) in [
        (["runtime", "use", "r2"], "stop"),
        (["profile", "apply", "X1"], "emergency-stop"),
        (["runtime", "validate", "r2"], "stop"),
    ] {
        let w = std::sync::Arc::new(world_of("", &two_served(), MODELS, Build::SlowTarget).await);
        w.waiting().await;
        assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
        let starts = w.starts();
        std::fs::remove_file(w.dir.0.join("probing")).ok();
        let run = w.clone();
        let cli = tokio::task::spawn_blocking(move || run.cli(&command));
        w.probing().await;
        let code = w
            .admin(&format!("/admin/runtime/{stop}"), Value::Null)
            .await;
        assert_eq!(code, 200, "{}", w.d.log());
        let o = cli.await.unwrap();
        assert_eq!(o.status.code(), Some(5), "{command:?}: {}", both(&o));
        assert!(
            both(&o).contains("stopped in the meantime"),
            "{command:?}: {}",
            both(&o)
        );
        assert_eq!(w.starts(), starts, "{command:?}: {}", w.d.log());
        assert_eq!(w.status().await["runtime"]["health"], "stopped");
    }
}

/// The TUI's own path: the key, the prompt, `y`.
struct Screen {
    app: App,
    ctx: DispatchCtx,
    rx: tokio::sync::mpsc::Receiver<Event>,
}

impl Screen {
    async fn of(w: &World) -> Screen {
        let dir = w.d.runtime_dir().to_string_lossy().into_owned();
        let env = |k: &str| (k == "XDG_RUNTIME_DIR").then(|| dir.clone());
        let paths = RuntimePaths::from_env(&env).unwrap();
        let port =
            w.d.url("/")
                .split(':')
                .next_back()
                .unwrap()
                .trim_end_matches('/')
                .parse();
        let (client, _) = lazyllama::client::connect(Some(&paths), port.unwrap())
            .await
            .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let ctx = DispatchCtx {
            tx,
            client: Default::default(),
        };
        *ctx.client.write().unwrap() = Some(client);
        Screen {
            app: App::default(),
            ctx,
            rx,
        }
    }

    fn press(&mut self, key: char) {
        let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE);
        if let Some(a) = route_key(&mut self.app, &key) {
            dispatch(a, &mut self.app, &self.ctx);
        }
    }

    /// Take what arrives for a while.
    async fn settle(&mut self) {
        let wait = Duration::from_millis(700);
        while let Ok(Some(e)) = tokio::time::timeout(wait, self.rx.recv()).await {
            apply_event(&mut self.app, e);
        }
    }

    fn drawn(&mut self) -> String {
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| lazyllama::tui::draw(f, &mut self.app)).unwrap();
        format!("{}", t.backend())
    }
}

/// Verifies: REQ-DMN-012/AC1, REQ-TUI-013/AC1
///
/// A restart that was confirmed for a runtime that ran does not start one that was stopped in
/// the meantime. With the stop on the screen, the confirmation is a new request.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_confirmed_after_a_stop_needs_the_stop_on_the_screen() {
    let w = world("", &served("S1")).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    let mut tui = Screen::of(&w).await;
    tui.press('R');
    tui.settle().await;
    let screen = tui.drawn();
    assert!(!screen.contains("is stopped"), "{screen}");
    assert!(w.cli(&["service", "stop", "--yes"]).status.success());
    tui.press('y');
    tui.settle().await;
    assert_eq!(w.starts(), 1, "{}", w.d.log());
    let log = format!("{:?}", tui.app.logs);
    assert!(log.contains("stopped in the meantime"), "{log}");
    tui.press('R');
    tui.settle().await;
    let screen = tui.drawn();
    assert!(screen.contains("the runtime is stopped"), "{screen}");
    tui.press('y');
    w.until("healthy", |s| s["runtime"]["health"] == "healthy")
        .await;
    assert_eq!(w.starts(), 2, "{}", w.d.log());
}

impl World {
    /// A runtime that runs: the first request starts it, and `use`, which the operator does,
    /// brings it back after a stop.
    async fn chat_or_start(&self) -> u16 {
        let (code, _) = self
            .admin_post("/admin/profile/apply", &json!({ "profile": "S1" }))
            .await;
        self.until("healthy", |s| s["runtime"]["health"] == "healthy")
            .await;
        code
    }
}
