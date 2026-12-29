#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.18: CPU-only helper instances (REQ-RT-023, REQ-CFG-014), with the real daemon, the real
//! guard and `fake-llama-server`.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port, wait_exit};
use common::runtime_rig::{fake_bin, fake_nvidia_smi, proc_stat};
use lazyllama::config::{HelperRole, parse_v2};
use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
use lazyllama::events::Event;
use lazyllama::runtime::backend::Backend;
use lazyllama::runtime::helper_board::{HelperState, HelperStatus, Timing};
use lazyllama::runtime::helper_instances::start_all;
use lazyllama::runtime::instances::{Instances, MainCfg};
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::process::Spawner;

use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(25);
/// What the runtime env of that test sets and a helper must not get.
const GPU_NAMES: [&str; 9] = [
    "LLAMA_ARG_N_GPU_LAYERS",
    "LLAMA_ARG_DEVICE",
    "LLAMA_ARG_MODELS_DIR",
    "HIP_VISIBLE_DEVICES",
    "ROCR_VISIBLE_DEVICES",
    "GPU_DEVICE_ORDINAL",
    "GGML_VK_VISIBLE_DEVICES",
    "ONEAPI_DEVICE_SELECTOR",
    "ZE_AFFINITY_MASK",
];
const RESET_LINE: &str = "the back-off starts again";

/// The help of the captured upstream build: it lists every flag and env name a helper needs.
fn upstream(file: &str) -> String {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a"
    );
    std::fs::read_to_string(format!("{dir}/{file}")).unwrap()
}

/// `help` without the option whose first line holds `flag`, and without its description.
fn without_option(help: &str, flag: &str) -> String {
    let mut skipping = false;
    let mut out = String::new();
    for line in help.lines() {
        if line.starts_with('-') {
            skipping = line
                .split_whitespace()
                .any(|t| t.trim_end_matches(',') == flag);
        }
        if !skipping {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn q(s: &str) -> String {
    format!("{s:?}")
}

fn qp(p: &Path) -> String {
    q(&p.display().to_string())
}

fn gguf(path: &Path) {
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&[0u8; 28]);
    std::fs::write(path, bytes).unwrap();
}

fn alive(pid: u32) -> bool {
    proc_stat(pid).is_some_and(|p| !p.zombie)
}

fn kill(pid: u32) {
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
}

async fn until<T>(
    what: &str,
    log: impl Fn() -> String,
    mut f: impl AsyncFnMut() -> Option<T>,
) -> T {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < end, "{what} within {WAIT:?}\n{}", log());
        tokio::time::sleep(POLL).await;
    }
}

/// One fake runtime on disk, with its own help, scenario and record.
struct FakeRt {
    dir: PathBuf,
}

impl FakeRt {
    fn new(root: &Path, name: &str, help: &str, scenario: &str) -> FakeRt {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(fake_bin(), dir.join("llama-server")).unwrap();
        std::fs::write(dir.join("help.txt"), help).unwrap();
        std::fs::write(dir.join("version.txt"), upstream("version.txt")).unwrap();
        std::fs::write(dir.join("scenario.toml"), scenario).unwrap();
        std::fs::write(dir.join("record.jsonl"), "").unwrap();
        FakeRt { dir }
    }

    fn table(&self, id: &str, extra_env: &str, extra: &str) -> String {
        format!(
            "[runtimes.{id}]\ntype = \"llama.cpp\"\nserver = {}\n{extra}\n\
             env = {{ FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}, FAKE_SCENARIO = {}, \
             FAKE_RECORD = {}{extra_env} }}\n\n",
            qp(&self.dir.join("llama-server")),
            qp(&self.dir.join("help.txt")),
            qp(&self.dir.join("version.txt")),
            qp(&self.dir.join("scenario.toml")),
            qp(&self.dir.join("record.jsonl")),
        )
    }

    fn records(&self, kind: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("record.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["kind"] == kind)
            .collect()
    }

    /// (pid, argv) of each process start.
    fn starts(&self) -> Vec<(u32, Vec<String>)> {
        self.records("argv")
            .iter()
            .map(|e| {
                let argv = e["argv"].as_array().unwrap();
                (
                    e["pid"].as_u64().unwrap() as u32,
                    argv.iter()
                        .map(|a| a.as_str().unwrap().to_string())
                        .collect(),
                )
            })
            .collect()
    }

    /// (pid, argv) of the newest start with `--alias <id>`.
    fn start_of(&self, id: &str) -> Option<(u32, Vec<String>)> {
        self.starts()
            .into_iter()
            .rev()
            .find(|(_, a)| value_of(a, "--alias") == Some(id))
    }

    fn env_of(&self, pid: u32) -> Value {
        self.records("env")
            .into_iter()
            .find(|e| e["pid"] == pid)
            .map(|e| e["env"].clone())
            .unwrap_or_default()
    }
}

fn value_of<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).map(String::as_str)
}

/// Directories, two main runtimes `r1`, `r2` and the helpers' runtime `h`.
struct Site {
    root: ShortDir,
    smi: ShortDir,
    r1: FakeRt,
    r2: FakeRt,
    h: FakeRt,
    control: u16,
    upstream: u16,
}

struct Opts<'a> {
    help: &'a str,
    /// Appended to the scenario of the helpers' runtime.
    scenario: &'a str,
}

impl Site {
    fn new(o: Opts) -> Site {
        let root = ShortDir::new("hp");
        let main =
            "[[models]]\nid = \"A\"\nloaded = false\n\n[[models]]\nid = \"B\"\nloaded = false\n";
        let full = upstream("help.txt");
        let help = if o.help.is_empty() { &full } else { o.help };
        Site {
            smi: fake_nvidia_smi(&[1000]),
            r1: FakeRt::new(&root.0, "r1", &full, main),
            r2: FakeRt::new(&root.0, "r2", &full, main),
            h: FakeRt::new(&root.0, "h", help, o.scenario),
            control: free_port(),
            upstream: free_port(),
            root,
        }
    }

    fn model(&self, name: &str) -> PathBuf {
        let p = self.root.0.join(name);
        if !p.exists() {
            gguf(&p);
        }
        p
    }

    fn helper(&self, id: &str, role: &str, port: u16, extra: &str) -> String {
        format!(
            "[helpers.{id}]\nrole = \"{role}\"\nruntime = \"h\"\nmodel = {}\nport = {port}\n{extra}\n",
            qp(&self.model("helper.gguf"))
        )
    }

    fn config(&self, env: &str, helpers: &str) -> String {
        format!(
            "schema_version = 2\n\n[daemon]\nport = {}\ndefault_runtime = \"r1\"\n\
             service_name = \"lazyllama-test-none\"\n\n[security]\nrequire_auth = false\n\n\
             [upstream]\nport = {}\n\n{}{}{}\
             [profiles.A]\nruntime = \"r1\"\nmodel = {}\n\n\
             [profiles.B]\nruntime = \"r2\"\nmodel = {}\n\n{helpers}",
            self.control,
            self.upstream,
            self.r1.table("r1", "", ""),
            self.r2.table("r2", "", "channel = \"testing\""),
            self.h.table("h", env, ""),
            qp(&self.model("a.gguf")),
            qp(&self.model("b.gguf")),
        )
    }

    fn start(self, o_env: &str, helpers: &str) -> Run {
        let path = format!(
            "{}:{}",
            self.smi.0.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        self.start_on_path(o_env, helpers, &path)
    }

    fn start_on_path(self, o_env: &str, helpers: &str, path: &str) -> Run {
        let config = self.config(o_env, helpers);
        let state = self.root.0.join("state").display().to_string();
        let data = self.root.0.join("data").display().to_string();
        let d = DaemonProc::start_config(
            self.control,
            &config,
            &[
                ("PATH", path),
                ("XDG_STATE_HOME", &state),
                ("XDG_DATA_HOME", &data),
            ],
        );
        Run { d, site: self }
    }
}

/// A running daemon and its site. The daemon drops first.
struct Run {
    d: DaemonProc,
    site: Site,
}

impl Run {
    async fn status(&self) -> Value {
        let url = self.d.url("/v1/status");
        match reqwest::get(url).await {
            Ok(r) => r.json().await.unwrap_or_default(),
            Err(_) => Value::Null,
        }
    }

    /// `status.helpers.<id>` once `want` holds for it.
    async fn helper(&self, id: &str, what: &str, want: impl Fn(&Value) -> bool) -> Value {
        until(
            &format!("helper {id}: {what}"),
            || self.d.log(),
            async || {
                let h = self.status().await["helpers"][id].clone();
                want(&h).then_some(h)
            },
        )
        .await
    }

    async fn ready(&self, id: &str) -> Value {
        self.helper(id, "ready", |h| h["state"] == "ready").await
    }

    /// The daemon's pid of the helper and the runtime process's own pid.
    async fn pids(&self, id: &str) -> (u32, u32) {
        let guard = self.ready(id).await["pid"].as_u64().unwrap() as u32;
        let (server, _) = self.site.h.start_of(id).unwrap();
        (guard, server)
    }

    async fn main_pid(&self, rt: &FakeRt, after: usize) -> u32 {
        until(
            "a main runtime start",
            || self.d.log(),
            async || {
                let s = rt.starts();
                (s.len() > after).then(|| s[s.len() - 1].0)
            },
        )
        .await
    }

    async fn main_healthy(&self) {
        until(
            "a healthy main runtime",
            || self.d.log(),
            async || (self.status().await["runtime"]["health"] == "healthy").then_some(()),
        )
        .await
    }

    async fn cli(&self, args: &[&str]) -> (Option<i32>, String) {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"));
        cmd.arg("--config")
            .arg(self.d.config_path())
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", self.d.runtime_dir())
            .env_remove("XDG_CONFIG_HOME")
            .kill_on_drop(true);
        let o = tokio::time::timeout(Duration::from_secs(90), cmd.output())
            .await
            .expect("the CLI never ended")
            .unwrap();
        let text = String::from_utf8_lossy(&o.stdout) + String::from_utf8_lossy(&o.stderr);
        (o.status.code(), text.into_owned())
    }

    fn key_file(&self, id: &str) -> PathBuf {
        self.d
            .runtime_dir()
            .join(format!("lazyllama/helper-{id}.key"))
    }
}

const PLAIN: Opts = Opts {
    help: "",
    scenario: "",
};

fn one_embed(site: &Site, port: u16) -> String {
    site.helper("embed", "embedding", port, "")
}

/// Verifies: REQ-RT-023/AC1, REQ-RT-023/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_argv_and_env_have_no_gpu() {
    let site = Site::new(PLAIN);
    let (p1, p2) = (free_port(), free_port());
    let helpers = format!(
        "{}{}",
        site.helper(
            "embed",
            "embedding",
            p1,
            "threads = 3\nctx_size = 512\nprocess_env = { LLAMA_HELPER_NOTE = \"kept\" }"
        ),
        site.helper("rank", "rerank", p2, ""),
    );
    // the runtime's env would show a GPU and offload to it
    let gpu = ", CUDA_VISIBLE_DEVICES = \"0\", LLAMA_ARG_N_GPU_LAYERS = \"99\", \
               LLAMA_ARG_DEVICE = \"CUDA0\", LLAMA_ARG_MODELS_DIR = \"/nowhere\", \
               HIP_VISIBLE_DEVICES = \"0\", ROCR_VISIBLE_DEVICES = \"0\", GPU_DEVICE_ORDINAL = \"0\", \
               GGML_VK_VISIBLE_DEVICES = \"0\", ONEAPI_DEVICE_SELECTOR = \"level_zero:0\", \
               ZE_AFFINITY_MASK = \"0\"";
    let run = site.start(gpu, &helpers);
    let embed = run.ready("embed").await;
    let rank = run.ready("rank").await;
    for (h, role, port) in [(&embed, "embedding", p1), (&rank, "rerank", p2)] {
        assert_eq!(h["role"], role, "{h}");
        assert_eq!(h["port"], port, "{h}");
        assert_eq!(h["health"], "healthy", "{h}");
        assert_eq!(h["restarts"], 0, "{h}");
        assert!(h["reason"].is_null(), "{h}");
        assert!(alive(h["pid"].as_u64().unwrap() as u32), "{h}");
    }
    let (server, argv) = run.site.h.start_of("embed").unwrap();
    let model = run.site.model("helper.gguf").display().to_string();
    let key = run.key_file("embed");
    for (flag, value) in [
        ("--model", model.as_str()),
        ("--alias", "embed"),
        ("--host", "127.0.0.1"),
        ("--port", &p1.to_string()),
        ("--n-gpu-layers", "0"),
        ("--device", "none"),
        ("--threads", "3"),
        ("--ctx-size", "512"),
        ("--api-key-file", &key.display().to_string()),
    ] {
        assert_eq!(value_of(&argv, flag), Some(value), "{flag} in {argv:?}");
    }
    assert!(argv.iter().any(|a| a == "--embedding"), "{argv:?}");
    assert!(!argv.iter().any(|a| a == "--rerank"), "{argv:?}");
    let (rank_server, rank_argv) = run.site.h.start_of("rank").unwrap();
    assert!(rank_argv.iter().any(|a| a == "--rerank"), "{rank_argv:?}");
    assert_eq!(value_of(&rank_argv, "--pooling"), Some("rank"));
    assert_eq!(value_of(&rank_argv, "--n-gpu-layers"), Some("0"));
    assert_eq!(value_of(&rank_argv, "--device"), Some("none"));
    assert!(!rank_argv.iter().any(|a| a == "--threads"), "{rank_argv:?}");
    for pid in [server, rank_server] {
        let env = run.site.h.env_of(pid);
        assert_eq!(env["CUDA_VISIBLE_DEVICES"], "", "{env}");
        for gone in GPU_NAMES {
            assert!(env.get(gone).is_none(), "{gone} reached a helper: {env}");
        }
    }
    assert_eq!(run.site.h.env_of(server)["LLAMA_HELPER_NOTE"], "kept");
    let log = run.d.log();
    let dropped: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("dropped from the env of helper embed"))
        .collect();
    assert_eq!(dropped.len(), 1, "{log}");
    assert!(
        dropped[0].contains("LLAMA_ARG_N_GPU_LAYERS"),
        "{}",
        dropped[0]
    );
    assert!(
        log.contains("CUDA_VISIBLE_DEVICES=\"\""),
        "the env record: {log}"
    );
    // the key: a 0600 file, and nowhere else
    let mode = std::fs::metadata(&key).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let secret = std::fs::read_to_string(&key).unwrap();
    assert!(secret.len() >= 32, "a random key");
    assert_ne!(
        secret,
        std::fs::read_to_string(run.key_file("rank")).unwrap()
    );
    let status = run.status().await.to_string();
    for (where_, text) in [
        ("status", status.clone()),
        ("log", run.d.log()),
        ("argv", argv.join(" ")),
        ("env", run.site.h.env_of(server).to_string()),
    ] {
        assert!(!text.contains(&secret), "the key is in the {where_}");
    }
    // no host path in an inference-scope answer
    assert!(!status.contains(&model), "{status}");
    let (code, text) = run.cli(&["status"]).await;
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("helper:    embed ready"), "{text}");
    assert_eq!(run.status().await["daemon_state"], "READY");
}

/// Verifies: REQ-RT-023/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_env_that_would_show_a_gpu_refuses_that_helper() {
    let site = Site::new(PLAIN);
    let entries = [
        ("cuda", "CUDA_VISIBLE_DEVICES", "0"),
        ("layers", "LLAMA_ARG_N_GPU_LAYERS", "4"),
        ("device", "LLAMA_ARG_DEVICE", "CUDA0"),
        ("router", "LLAMA_ARG_MODELS_PRESET", "/x.ini"),
        ("hip", "HIP_VISIBLE_DEVICES", "0"),
        ("rocr", "ROCR_VISIBLE_DEVICES", "0"),
        ("ordinal", "GPU_DEVICE_ORDINAL", "0"),
        ("vulkan", "GGML_VK_VISIBLE_DEVICES", "0"),
        ("oneapi", "ONEAPI_DEVICE_SELECTOR", "level_zero:0"),
        ("zero", "ZE_AFFINITY_MASK", "0"),
    ];
    let mut helpers = one_embed(&site, free_port());
    for (id, key, value) in entries {
        let extra = format!("process_env = {{ {key} = \"{value}\" }}");
        helpers.push_str(&site.helper(id, "embedding", free_port(), &extra));
    }
    let run = site.start("", &helpers);
    run.ready("embed").await;
    for (id, key, _) in entries {
        let h = run
            .helper(id, "refused", |h| h["state"] == "unavailable")
            .await;
        let why = h["reason"].as_str().unwrap();
        assert!(why.starts_with("CONFIG_INVALID"), "{why}");
        assert!(why.contains(&format!("process_env.{key}")), "{why}");
        assert!(h["pid"].is_null(), "{h}");
        assert!(run.site.h.start_of(id).is_none(), "{id} was started");
    }
    run.main_healthy().await;
}

/// Verifies: REQ-RT-008/AC2, REQ-RT-023/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_env_value_that_the_help_does_not_list_refuses_that_helper() {
    let site = Site::new(PLAIN);
    let mut helpers = one_embed(&site, free_port());
    let extra = "process_env = { LLAMA_ARG_FLASH_ATTN = \"sometimes\" }";
    helpers.push_str(&site.helper("odd", "embedding", free_port(), extra));
    let run = site.start("", &helpers);
    run.ready("embed").await;
    let h = run
        .helper("odd", "refused", |h| h["state"] == "unavailable")
        .await;
    let why = h["reason"].as_str().unwrap();
    assert!(why.contains("LLAMA_ARG_FLASH_ATTN"), "{why}");
    assert!(!why.contains("sometimes"), "{why}");
    assert!(run.site.h.start_of("odd").is_none(), "it was started");
}

/// Verifies: REQ-RT-023/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_role_flag_no_spawn_main_runs() {
    let help = without_option(&upstream("help.txt"), "--embedding");
    let help = without_option(&help, "--pooling");
    assert!(!help.contains("--embeddings") && help.contains("--rerank"));
    let site = Site::new(Opts {
        help: &help,
        ..PLAIN
    });
    let helpers = format!(
        "{}{}",
        one_embed(&site, free_port()),
        site.helper("rank", "rerank", free_port(), "")
    );
    let run = site.start("", &helpers);
    for (id, flag) in [("embed", "--embedding"), ("rank", "--pooling")] {
        let h = run
            .helper(id, "unavailable", |h| h["state"] == "unavailable")
            .await;
        let why = h["reason"].as_str().unwrap();
        assert!(why.starts_with("RUNTIME_CAPABILITY_MISSING"), "{why}");
        assert!(why.contains(flag), "{why}");
        assert!(h["pid"].is_null() && h["health"].is_null(), "{h}");
        assert_eq!(h["restarts"], 0, "{h}");
    }
    run.main_healthy().await;
    assert!(run.site.h.starts().is_empty(), "a helper was spawned");
    assert_eq!(run.status().await["daemon_state"], "READY");
}

/// Verifies: REQ-RT-023/AC4
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_pid_survives_main_switch_and_main_crash() {
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    let (guard, server) = run.pids("embed").await;
    run.main_healthy().await;
    let same = async |what: &str| {
        assert!(
            alive(guard) && alive(server),
            "the helper died: {what}\n{}",
            run.d.log()
        );
        let h = run.status().await["helpers"]["embed"].clone();
        assert_eq!(h["pid"], guard, "{what}: {h}");
        assert_eq!(h["state"], "ready", "{what}: {h}");
        assert_eq!(h["restarts"], 0, "{what}: {h}");
        assert_eq!(run.site.h.starts().len(), 1, "{what}");
    };
    for args in [
        &["runtime", "validate", "r2"][..],
        &["runtime", "use", "r2"],
        &["profile", "apply", "A"],
        &["profile", "apply", "B"],
        &["service", "restart"],
        &["service", "stop", "--yes"],
        &["service", "start"],
        &["runtime", "promote", "r2", "--to", "r1"],
    ] {
        let (code, text) = run.cli(args).await;
        assert_eq!(code, Some(0), "{args:?}: {text}\n{}", run.d.log());
        same(&args.join(" ")).await;
    }
    let token = std::fs::read_to_string(run.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let answer = reqwest::Client::new()
        .post(run.d.url("/admin/runtime/emergency-stop"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert!(answer.status().is_success(), "{answer:?}");
    same("kill-switch").await;
    let (code, text) = run.cli(&["service", "start"]).await;
    assert_eq!(code, Some(0), "{text}");
    same("start after the kill-switch").await;
    run.main_healthy().await;
    let started = [&run.site.r1, &run.site.r2];
    let main = started
        .iter()
        .flat_map(|rt| rt.starts())
        .map(|(pid, _)| pid)
        .find(|pid| alive(*pid))
        .expect("a main runtime runs");
    kill(main);
    until(
        "the daemon saw the main crash",
        || run.d.log(),
        async || (run.status().await["daemon_state"] == "CRASHED").then_some(()),
    )
    .await;
    same("main crash").await;
}

/// Verifies: REQ-RT-023/AC4, REQ-ERR-004/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_crash_restarts_without_touching_main() {
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    let (guard, server) = run.pids("embed").await;
    run.main_healthy().await;
    let main = run.main_pid(&run.site.r1, 0).await;
    let killed = Instant::now();
    kill(server);
    let down = run
        .helper("embed", "restarting", |h| h["state"] == "restarting")
        .await;
    assert!(down["pid"].is_null() && down["health"].is_null(), "{down}");
    assert!(
        down["reason"].as_str().unwrap().contains("exited"),
        "{down}"
    );
    assert_eq!(run.status().await["daemon_state"], "READY");
    let again = run
        .helper("embed", "ready again", |h| {
            h["state"] == "ready" && h["restarts"] == 1
        })
        .await;
    // the back-off of REQ-RT-023/AC4 is not skipped
    let initial = Duration::from_millis(lazyllama::config::RECOVERY_BACKOFF_INITIAL_MS);
    assert!(killed.elapsed() >= initial, "{:?}", killed.elapsed());
    assert_ne!(again["pid"], guard);
    assert!(alive(main), "the main runtime was touched");
    assert_eq!(run.site.r1.starts().len(), 1);
    let status = run.status().await;
    assert_eq!(status["daemon_state"], "READY");
    let task = status["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "helper:embed")
        .unwrap_or_else(|| panic!("no helper task: {status}"));
    assert_eq!(task["restarts"], 1, "{task}");
    assert!(
        task["last_error"].as_str().unwrap().contains("exited"),
        "{task}"
    );
    assert!(
        run.d.log().contains("task helper:embed failed"),
        "{}",
        run.d.log()
    );
}

/// Verifies: REQ-RT-023/AC5
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_helper_process_2s_after_daemon_sigkill() {
    for scenario in ["", "ignore_sigterm = true\n"] {
        for graceful in [false, true] {
            let site = Site::new(Opts { scenario, ..PLAIN });
            let helpers = one_embed(&site, free_port());
            let mut run = site.start("", &helpers);
            let (guard, server) = run.pids("embed").await;
            let key = run.key_file("embed");
            if graceful {
                let pid = rustix::process::Pid::from_raw(run.d.pid() as i32).unwrap();
                rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
                let status = wait_exit(&mut run.d.child, WAIT);
                assert!(status.is_some_and(|s| s.success()), "{}", run.d.log());
                assert!(!key.exists(), "the key file stays after a graceful exit");
            } else {
                run.d.child.kill().unwrap();
                run.d.child.wait().unwrap();
            }
            let end = Instant::now() + Duration::from_secs(2);
            while alive(guard) || alive(server) {
                assert!(
                    Instant::now() < end,
                    "a helper process is left (graceful {graceful}, {scenario:?})\n{}",
                    run.d.log()
                );
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

/// Verifies: REQ-RT-023/AC3, REQ-CFG-014/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_port_in_use_fails_only_that_helper() {
    let site = Site::new(PLAIN);
    let port = free_port();
    let holder = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let helpers = format!(
        "{}{}",
        one_embed(&site, port),
        site.helper("rank", "rerank", free_port(), "")
    );
    let run = site.start("", &helpers);
    let h = run
        .helper("embed", "unavailable", |h| h["state"] == "unavailable")
        .await;
    let why = h["reason"].as_str().unwrap();
    assert!(why.starts_with("RUNTIME_START_FAILED"), "{why}");
    assert!(why.contains(&format!("port {port}")), "{why}");
    run.ready("rank").await;
    run.main_healthy().await;
    assert!(run.site.h.start_of("embed").is_none());
    assert_eq!(run.status().await["daemon_state"], "READY");
    // tried again with the back-off
    drop(holder);
    let h = run.ready("embed").await;
    assert_eq!(h["restarts"], 0, "the first process of this helper: {h}");
}

/// Verifies: REQ-CFG-014/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_helper_model_does_not_fail_the_daemon_and_is_tried_again() {
    let site = Site::new(PLAIN);
    let model = site.root.0.join("later.gguf");
    let helpers = format!(
        "[helpers.embed]\nrole = \"embedding\"\nruntime = \"h\"\nmodel = {}\nport = {}\n",
        qp(&model),
        free_port()
    );
    let run = site.start("", &helpers);
    let h = run
        .helper("embed", "unavailable", |h| h["state"] == "unavailable")
        .await;
    let why = h["reason"].as_str().unwrap();
    assert!(why.starts_with("MODEL_NOT_FOUND"), "{why}");
    assert!(!why.contains("later.gguf"), "a host path: {why}");
    run.main_healthy().await;
    gguf(&model);
    run.ready("embed").await;
}

/// Verifies: REQ-RT-023/AC3
///
/// A missing capability is looked at again only when the binary or the config changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capability_given_by_a_reload_starts_the_helper() {
    let help = without_option(&upstream("help.txt"), "--embedding");
    let site = Site::new(Opts {
        help: &help,
        ..PLAIN
    });
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    run.helper("embed", "unavailable", |h| h["state"] == "unavailable")
        .await;
    // the operator rebuilds the runtime with the flag
    std::fs::write(run.site.h.dir.join("help.txt"), upstream("help.txt")).unwrap();
    let server = run.site.h.dir.join("llama-server");
    let mut bytes = std::fs::read(&server).unwrap();
    bytes.extend_from_slice(b"\nrebuilt\n");
    let next = run.site.h.dir.join("llama-server.new");
    std::fs::write(&next, bytes).unwrap();
    std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&next, &server).unwrap();
    let end =
        Instant::now() + Duration::from_millis(lazyllama::config::RECOVERY_BACKOFF_MAX_MS / 2);
    while run.status().await["helpers"]["embed"]["state"] != "ready" {
        assert!(Instant::now() < end, "{}", run.d.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Verifies: REQ-RT-023/AC4
///
/// The process guard of the TUI's terminate and kill protects a helper's tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_process_guard_protects_helpers_and_the_main_runtime() {
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    let (guard, server) = run.pids("embed").await;
    run.main_healthy().await;
    let main = run.main_pid(&run.site.r1, 0).await;
    let token = std::fs::read_to_string(run.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    for pid in [guard, server, main] {
        let id = lazyllama::process::identity(pid).unwrap();
        let answer: Value = reqwest::Client::new()
            .post(run.d.url(&format!("/admin/processes/{pid}/kill")))
            .bearer_auth(token.trim())
            .json(&json!({
                "name": "llama-server",
                "start_time_ticks": id.start_time_ticks,
                "uid": id.uid,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let line = answer["result"].as_str().unwrap_or_default();
        assert!(
            line.contains("refused PROCESS_PROTECTED"),
            "{pid}: {answer}"
        );
        if pid == main {
            assert!(line.contains("through its lifecycle (Ctrl+K)"), "{line}");
        } else {
            for part in [
                "helper \"embed\"",
                "Ctrl+K and `service stop` do not stop it",
                "restart the daemon",
            ] {
                assert!(line.contains(part), "{part} in {line}");
            }
        }
        assert!(alive(pid), "{pid} was killed");
    }
}

// ---------------------------------------------------------------- with short delays

/// The helpers of a real `Instances`, with delays that a test can wait for. No main runtime.
struct Direct {
    /// The fake's directory; the helpers are stopped by each test before it goes.
    root: ShortDir,
    rt: FakeRt,
    shared: Arc<Shared>,
    events: mpsc::Receiver<Event>,
}

fn direct(scenario: &str, timing: Timing) -> Direct {
    direct_with(Setup::default(), scenario, timing)
}

/// What a test changes of the one helper.
#[derive(Default)]
struct Setup {
    /// The help of the runtime; empty: the captured one.
    help: String,
    /// More keys of `[helpers.embed]`.
    extra: &'static str,
    /// A directory where the key file belongs, so that it cannot be written.
    key_blocked: bool,
    /// A shell script in place of the server.
    script: Option<&'static str>,
}

fn direct_with(setup: Setup, scenario: &str, timing: Timing) -> Direct {
    let root = ShortDir::new("hd");
    let help = match setup.help.as_str() {
        "" => upstream("help.txt"),
        h => h.to_string(),
    };
    if setup.key_blocked {
        std::fs::create_dir(root.0.join("helper-embed.key")).unwrap();
    }
    let rt = FakeRt::new(&root.0, "h", &help, scenario);
    if let Some(body) = setup.script {
        let server = rt.dir.join("llama-server");
        std::fs::write(&server, body).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let model = root.0.join("helper.gguf");
    gguf(&model);
    let text = format!(
        "schema_version = 2\n\n{}[helpers.embed]\nrole = \"embedding\"\nruntime = \"h\"\n\
         model = {}\nport = {}\n{}\n",
        rt.table("h", "", ""),
        qp(&model),
        free_port(),
        setup.extra
    );
    let cfg = parse_v2(&text, &root.0.join("config.toml"), &|_| None).unwrap();
    let backend = LlamaCpp::new(
        "h",
        rt.dir.join("llama-server"),
        PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
        Spawner::start().unwrap(),
        200,
    )
    .unwrap();
    let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
    backends.insert("h".into(), Arc::new(backend));
    let host = HostFacts {
        cpu_name: "cpu".into(),
        cpu_cores: 4,
        ram_total_gb: 8.0,
        gpu_name: "none".into(),
        vram_total_gb: 0.0,
        has_nvidia: false,
    };
    let shared = Shared::new(host, RuntimeModeName::Managed);
    let inst = Instances::new(
        cfg,
        backends,
        vec![("PATH".into(), "/usr/bin:/bin".into())],
        MainCfg {
            port: free_port(),
            router_ini: None,
            state_dir: root.0.join("state"),
            key_file: root.0.join("runtime.key"),
            api_key: "k".into(),
        },
        shared.clone(),
    )
    .unwrap();
    let (tx, events) = mpsc::channel(64);
    start_all(&inst, &root.0, &tx, timing);
    Direct {
        root,
        rt,
        shared,
        events,
    }
}

impl Direct {
    async fn until(&self, what: &str, want: impl Fn(&HelperStatus) -> bool) -> HelperStatus {
        until(
            what,
            || self.shared.recent_logs().join("\n"),
            async || self.shared.helpers.get("embed").filter(|s| want(s)),
        )
        .await
    }

    /// Kill the running helper and return how long the next one took to start.
    async fn crash(&self) -> Duration {
        self.until("ready", |s| s.state == HelperState::Ready).await;
        let before = self.rt.starts().len();
        let at = Instant::now();
        kill(self.rt.starts()[before - 1].0);
        until("the next start", String::new, async || {
            (self.rt.starts().len() > before).then_some(())
        })
        .await;
        at.elapsed()
    }
}

/// Verifies: REQ-RT-023/AC4
///
/// A helper that runs and never becomes healthy is ended after the load budget, as a crash, and
/// is never offered to the helper routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_that_never_becomes_healthy_counts_as_a_crash() {
    let timing = Timing {
        load_budget: Duration::from_millis(500),
        backoff_initial: Duration::from_millis(100),
        backoff_max: Duration::from_millis(200),
    };
    let mut d = direct(
        "[routes.\"GET /health\"]\nkind = \"status\"\ncode = 503\nbody = \"loading\"\n",
        timing,
    );
    let first = d
        .until("waiting for health", |s| {
            s.state == HelperState::Starting && s.health.is_some()
        })
        .await;
    assert!(first.health.unwrap().starts_with("unhealthy"));
    assert!(
        d.shared
            .helpers
            .endpoint(HelperRole::Embedding, "embed")
            .is_err()
    );
    let pid = first.pid.unwrap();
    d.until("a second process", |s| s.restarts >= 1).await;
    assert!(!alive(pid), "the unhealthy helper still runs");
    let Some(Event::TaskFailed { name, error, .. }) = d.events.recv().await else {
        panic!("no task failure");
    };
    assert_eq!(name, "helper:embed");
    assert!(
        error.contains("did not become healthy within 500 ms"),
        "{error}"
    );
    d.shared.helpers.stop_all().await;
    assert_eq!(
        d.shared.helpers.get("embed").unwrap().state,
        HelperState::Stopped
    );
}

/// Verifies: REQ-RT-023/AC4
///
/// The delay doubles with each crash and starts again from the initial one after the helper was
/// ready for longer than the maximum delay. A ready helper gives its port and key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_back_off_starts_again_after_a_long_ready_time() {
    let max = Duration::from_secs(3);
    let timing = Timing {
        load_budget: Duration::from_secs(20),
        backoff_initial: Duration::from_millis(200),
        backoff_max: max,
    };
    let d = direct("", timing);
    let quick = [d.crash().await, d.crash().await, d.crash().await];
    for (took, delay) in quick.iter().zip([200, 400, 800]) {
        assert!(*took >= Duration::from_millis(delay), "{quick:?}");
    }
    d.until("ready", |s| s.state == HelperState::Ready).await;
    let endpoint = d.shared.helpers.endpoint(HelperRole::Embedding, "embed");
    let endpoint = endpoint.ok().expect("an endpoint");
    assert_eq!(
        Some(endpoint.port),
        d.shared.helpers.get("embed").map(|s| s.port)
    );
    let key = std::fs::read_to_string(d.root.0.join("helper-embed.key")).unwrap();
    assert!(endpoint.key == key, "the key of the file");
    // longer than the maximum delay: this is what is being waited for, not a readiness
    tokio::time::sleep(max + Duration::from_millis(300)).await;
    let resets = || {
        let all = d.shared.recent_logs();
        all.iter().filter(|l| l.contains(RESET_LINE)).count()
    };
    assert_eq!(resets(), 0, "a short ready time does not reset");
    let after = d.crash().await;
    assert!(after >= Duration::from_millis(200), "{after:?}");
    assert_eq!(resets(), 1, "{:?}", d.shared.recent_logs());
    d.until("ready", |s| s.state == HelperState::Ready).await;
    d.shared.helpers.stop_all().await;
    for (pid, _) in d.rt.starts() {
        assert!(!alive(pid), "pid {pid} is left");
    }
}

const FAST: Timing = Timing {
    load_budget: Duration::from_secs(20),
    backoff_initial: Duration::from_millis(50),
    backoff_max: Duration::from_millis(100),
};

/// The supervised task of the helper: how often it was run again, and why.
fn task(d: &Direct) -> (u32, Option<String>) {
    let all = d.shared.tasks.snapshot();
    let t = all.iter().find(|t| t.name == "helper:embed").unwrap();
    (t.restarts, t.last_error.clone())
}

/// Many back-off delays: what is waited for is that nothing happens.
async fn quiet() {
    tokio::time::sleep(FAST.backoff_max * 15).await;
}

/// Verifies: REQ-RT-023/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_capability_is_not_tried_again() {
    let setup = Setup {
        help: without_option(&upstream("help.txt"), "--embedding"),
        ..Setup::default()
    };
    let d = direct_with(setup, "", FAST);
    d.until("unavailable", |s| s.state == HelperState::Unavailable)
        .await;
    quiet().await;
    assert_eq!(task(&d), (0, None), "one attempt");
    assert!(d.rt.starts().is_empty(), "no spawn");
    d.shared.helpers.stop_all().await;
}

/// Verifies: REQ-RT-023/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_process_env_is_not_tried_again() {
    let setup = Setup {
        extra: "process_env = { CUDA_VISIBLE_DEVICES = \"0\" }",
        ..Setup::default()
    };
    let d = direct_with(setup, "", FAST);
    d.until("unavailable", |s| s.state == HelperState::Unavailable)
        .await;
    quiet().await;
    assert_eq!(task(&d), (0, None), "one attempt");
    assert!(d.rt.starts().is_empty(), "no spawn");
    let now = d.shared.helpers.get("embed").unwrap();
    assert_eq!(now.state, HelperState::Unavailable);
    d.shared.helpers.stop_all().await;
}

/// Verifies: REQ-RT-023/AC1
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_that_cannot_be_written_makes_the_helper_unavailable() {
    let setup = Setup {
        key_blocked: true,
        ..Setup::default()
    };
    let d = direct_with(setup, "", FAST);
    let h = d.shared.helpers.get("embed").expect("the helper is listed");
    assert_eq!(h.state, HelperState::Unavailable);
    let why = h.reason.unwrap();
    assert!(why.contains("key"), "{why}");
    assert!(!why.contains(&d.root.0.display().to_string()), "{why}");
    assert!(d.rt.starts().is_empty());
}

/// Answer 200 to every request on the port, as some other local server would.
fn squat(port: u16) -> tokio::task::JoinHandle<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut c, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            if c.read(&mut request).await.is_ok() {
                let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                let _ = c.write_all(ok).await;
            }
        }
    })
}

/// Verifies: REQ-RT-023/AC3, REQ-SEC-009/AC2
///
/// Another process answers on the helper's port: the helper is not ready and gives no key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_health_answer_of_another_process_does_not_make_a_helper_ready() {
    let d = direct("no_listen = true\n", FAST);
    let port = d.until("started", |s| s.pid.is_some()).await.port;
    until("the start record", String::new, async || {
        (!d.rt.starts().is_empty()).then_some(())
    })
    .await;
    let other = squat(port);
    let h = d
        .until("an answer was seen", |s| {
            s.state == HelperState::Ready || s.reason.as_deref().is_some_and(|r| r.contains("port"))
        })
        .await;
    assert_eq!(h.state, HelperState::Starting, "{h:?}");
    let why = h.reason.unwrap();
    assert!(why.contains("not this helper"), "{why}");
    assert!(
        d.shared
            .helpers
            .endpoint(HelperRole::Embedding, "embed")
            .is_err()
    );
    d.shared.helpers.stop_all().await;
    other.abort();
}

/// Verifies: REQ-RT-023/AC5
///
/// A guard that does not obey in time is killed: no second process, and `stop_all` returns
/// only when the tree is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tree_that_does_not_stop_is_killed_before_stop_all_returns() {
    let d = direct("", FAST);
    let guard = d
        .until("ready", |s| s.state == HelperState::Ready)
        .await
        .pid
        .unwrap();
    let server = d.rt.starts()[0].0;
    let pid = rustix::process::Pid::from_raw(guard as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::STOP).unwrap();
    let stuck = d.shared.helpers.stop_all().await;
    let left: Vec<u32> = [guard, server].into_iter().filter(|p| alive(*p)).collect();
    for pid in &left {
        kill(*pid); // a failed run leaves no stopped process behind
    }
    assert!(left.is_empty(), "left after stop_all: {left:?}");
    assert!(stuck.is_empty(), "{stuck:?}");
}

/// Verifies: REQ-CFG-011/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_runtime_of_a_running_helper_is_pending_until_it_starts_again() {
    const ENTRY: &str = "runtimes.h.env (helper embed)";
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    let (_, server) = run.pids("embed").await;
    let changed = run.site.config(", HELPER_NEW = \"1\"", &helpers);
    std::fs::write(run.d.config_path(), changed).unwrap();
    let (code, text) = run.cli(&["config", "reload"]).await;
    assert_eq!(code, Some(0), "{text}");
    let pending = |v: &Value| v["config"]["pending_restart"].to_string();
    let now = run.status().await;
    assert!(pending(&now).contains(ENTRY), "{now}");
    kill(server);
    run.helper("embed", "ready again", |h| {
        h["state"] == "ready" && h["restarts"] == 1
    })
    .await;
    let now = run.status().await;
    assert!(!pending(&now).contains(ENTRY), "{now}");
}

/// Verifies: REQ-RT-023/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runtime_without_the_device_option_is_started_and_the_log_says_what_it_can_use() {
    let help = without_option(&upstream("help.txt"), "--device");
    let site = Site::new(Opts {
        help: &help,
        ..PLAIN
    });
    let helpers = one_embed(&site, free_port());
    let run = site.start("", &helpers);
    run.ready("embed").await;
    let (_, argv) = run.site.h.start_of("embed").unwrap();
    assert!(!argv.iter().any(|a| a == "--device"), "{argv:?}");
    assert_eq!(value_of(&argv, "--n-gpu-layers"), Some("0"));
    let log = run.d.log();
    assert!(log.contains("can use a non-CUDA GPU"), "{log}");
}

/// The helper is healthy but not ready: its status says why.
async fn unproven(run: &Run, part: &str) {
    let h = run
        .helper("embed", part, |h| {
            h["reason"].as_str().is_some_and(|r| r.contains(part))
        })
        .await;
    assert_eq!(h["state"], "starting", "{h}");
    let why = h["reason"].as_str().unwrap();
    assert!(
        !why.contains(&run.site.root.0.display().to_string()) && !why.contains("/usr"),
        "a host path: {why}"
    );
}

/// Verifies: REQ-RT-023/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_ss_is_named_while_the_helper_waits() {
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    // the daemon start wants the three tools to be there; this `ss` cannot be run, as its
    // interpreter is missing, and no other one is on the PATH
    for (tool, script) in [
        ("journalctl", "#!/bin/sh\nexit 1\n"),
        ("systemctl", "#!/bin/sh\nexit 1\n"),
        ("ss", "#!/nonexistent/sh\n"),
    ] {
        let file = site.smi.0.join(tool);
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = site.smi.0.display().to_string();
    let run = site.start_on_path("", &helpers, &path);
    unproven(&run, "`ss` cannot be run").await;
}

/// Verifies: REQ-RT-023/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ss_that_hangs_is_cut_off_and_named() {
    let site = Site::new(PLAIN);
    let helpers = one_embed(&site, free_port());
    let ss = site.smi.0.join("ss");
    std::fs::write(&ss, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
    std::fs::set_permissions(&ss, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = site.start("", &helpers);
    unproven(&run, "`ss` did not answer").await;
}

/// Verifies: REQ-RT-023/AC3, REQ-ERR-004/AC2
///
/// `/health` answered, so the end is not reported as an unhealthy helper: the reason names the
/// other process, while it waits, at its end and in the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_a_helper_behind_another_listener_names_that_listener() {
    // as long as any wait of these tests, so that the squatter is seen well within it
    let timing = Timing {
        load_budget: WAIT,
        ..FAST
    };
    let mut d = direct("no_listen = true\n", timing);
    let port = d.until("started", |s| s.pid.is_some()).await.port;
    until("the start record", String::new, async || {
        (!d.rt.starts().is_empty()).then_some(())
    })
    .await;
    let other = squat(port);
    let Some(Event::TaskFailed { error, .. }) = d.events.recv().await else {
        panic!("no task failure");
    };
    d.shared.helpers.stop_all().await;
    other.abort();
    let mine = format!("served by pid {}", std::process::id());
    assert!(error.contains(&mine), "{error}");
    assert!(!error.contains("did not become healthy"), "{error}");
    let log = d.shared.recent_logs();
    let said = log
        .iter()
        .filter(|l| l.contains("HELPER") && l.contains(&mine));
    assert_eq!(
        said.count(),
        2,
        "once while it waits, once at its end: {log:?}"
    );
}

/// A stop returns only when the probe of a helper that was still looking is gone: the daemon
/// exits right after, and runs no destructor. The test's runtime has one thread, and the test
/// does not yield to it after `stop_all`, so the helper's task gets no later turn to end it.
///
/// Verifies: REQ-RT-023/AC5
#[tokio::test]
async fn stop_all_ends_the_probe_of_a_helper_before_it_returns() {
    let d = direct_with(
        Setup {
            script: Some(
                "#!/bin/sh\nsleep 600 &\nd=$(dirname \"$0\")\n\
                 echo \"$$ $!\" > \"$d/pids.tmp\" && mv \"$d/pids.tmp\" \"$d/pids\"\nwait\n",
            ),
            ..Setup::default()
        },
        "",
        Timing::default(),
    );
    let pids = d.rt.dir.join("pids");
    let probe: Vec<u32> = until("a probe", String::new, async || {
        let text = std::fs::read_to_string(&pids).ok()?;
        Some(
            text.split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect(),
        )
    })
    .await;

    assert!(d.shared.helpers.stop_all().await.is_empty());

    // no `.await` from here on. SIGKILL is delivered, not awaited: give the kernel a moment
    let running = |pid: &u32| proc_stat(*pid).is_some_and(|p| !p.zombie);
    let end = Instant::now() + Duration::from_secs(5);
    while probe.iter().any(running) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let left: Vec<u32> = probe.iter().copied().filter(running).collect();
    for pid in &left {
        kill(*pid);
    }
    assert!(left.is_empty(), "left running: {left:?} of {probe:?}");
}
