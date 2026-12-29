#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.14: `runtime validate` and `runtime promote` (REQ-RT-011, -012, -013), driven through a
//! real daemon, the real guard and `fake-llama-server`. No test touches a GPU, a real runtime
//! or a path outside its own directory.
mod common;
#[path = "runtime_channels/dead_worker.rs"]
mod dead_worker;
#[path = "runtime_channels/hardening.rs"]
mod hardening;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::{Gate, cmdline, fake_bin, fake_nvidia_smi, first_line, live_with_marker};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const SECRET: &str = "hf-s3cr3t-value-zz91";
const IMPL_LIB: &str = "libllama-server-impl.so";
const COMMON_LIB: &str = "libllama-common.so";

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(rel)
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

fn sha(p: &Path) -> String {
    Sha256::digest(std::fs::read(p).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn append(p: &Path, bytes: &[u8]) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
    f.write_all(bytes).unwrap();
}

#[derive(Default, Clone, Copy)]
struct Opts<'a> {
    /// Scenario text (route faults) of the candidate runtime.
    cand_faults: &'a str,
    main_faults: &'a str,
    /// Extra config text at the end.
    extra: &'a str,
    external: bool,
    /// Lines added to the candidate's `--help`.
    cand_help: &'a str,
}

struct World {
    d: DaemonProc,
    dir: ShortDir,
    _smi: ShortDir,
}

impl World {
    fn main_bin(&self) -> PathBuf {
        self.dir.0.join("main/llama-server")
    }
    fn cand_bin(&self) -> PathBuf {
        self.dir.0.join("cand/llama-server")
    }
    fn model(&self) -> PathBuf {
        self.dir.0.join("m/p1.gguf")
    }
    fn records_dir(&self) -> PathBuf {
        self.dir.0.join("data/validation")
    }

    fn new(o: Opts<'_>) -> World {
        let dir = ShortDir::new("ch");
        let root = &dir.0;
        for (n, pad) in [("main", false), ("cand", true)] {
            std::fs::create_dir_all(root.join(n)).unwrap();
            let s = root.join(n).join("llama-server");
            std::fs::copy(fake_bin(), &s).unwrap();
            if pad {
                append(&s, b"\nlazyllama-candidate-build\n");
            }
            for lib in [IMPL_LIB, COMMON_LIB] {
                std::fs::write(root.join(n).join(lib), format!("{n} {lib}")).unwrap();
            }
        }
        std::fs::create_dir_all(root.join("m")).unwrap();
        let mut gguf = b"GGUF".to_vec();
        gguf.extend_from_slice(&[0u8; 28]);
        std::fs::write(root.join("m/p1.gguf"), &gguf).unwrap();
        let env = |n: &str, faults: &str| {
            let scenario = root.join(format!("{n}.toml"));
            std::fs::write(
                &scenario,
                // top-level keys of `faults` must come before the first table
                format!(
                    "async_unload = true\n{}\n[[models]]\nid = \"P1\"\n\n{}",
                    if faults.starts_with('[') { "" } else { faults },
                    if faults.starts_with('[') { faults } else { "" },
                ),
            )
            .unwrap();
            // the test's own copy, so that it can change what a later build "lists"
            let help = root.join(format!("help-{n}.txt"));
            let mut text = std::fs::read_to_string(fixture("fake-a/help.txt")).unwrap();
            if n == "cand" {
                text.push_str(o.cand_help);
            }
            std::fs::write(&help, text).unwrap();
            let rec = root.join(format!("{n}.jsonl"));
            std::fs::write(&rec, "").unwrap();
            format!(
                "FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}",
                q(&scenario),
                q(&rec),
                q(&help),
                q(&fixture("fake-a/version.txt")),
            )
        };
        let control = free_port();
        let mode = if o.external {
            "runtime_process_mode = \"external\"\n"
        } else {
            ""
        };
        let cfg = format!(
            "# operator notes: keep me\nschema_version = 2\n\n[daemon]\nport = {control}\n\
             default_runtime = \"main\"\n{mode}\n\
             [security]\nrequire_auth = false\n\n[upstream]\nport = {up}\n\n\
             [storage]\ndata_dir = {data}\n\n\
             # the build in use\n[runtimes.main]\ntype = \"llama.cpp\" # trailing note\n\
             server = {ms} # where it lives\nenv = {{ {me} }}\nchannel = \"stable\"\n\n\
             [runtimes.cand]\ntype = \"llama.cpp\"\nserver = {cs}\nenv = {{ {ce}, HF_TOKEN_FILE = \"{SECRET}\" }}\n\
             channel = \"testing\"\n\n\
             # my profile\n[profiles.P1]\nruntime = \"main\"\nmodel = {m}\nctx_size = 4096\n\
             est_vram_gb = 1.0\nest_ram_gb = 1.0\n\n{extra}",
            up = free_port(),
            data = q(&root.join("data")),
            ms = q(&root.join("main/llama-server")),
            cs = q(&root.join("cand/llama-server")),
            me = env("main", o.main_faults),
            ce = env("cand", o.cand_faults),
            m = q(&root.join("m/p1.gguf")),
            extra = o
                .extra
                .replace("@MODEL@", &root.join("m/p1.gguf").display().to_string()),
        );
        let smi = fake_nvidia_smi(&[1000]);
        let path = format!(
            "{}:{}",
            smi.0.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let state = root.join("state").display().to_string();
        let d = DaemonProc::start_config(
            control,
            &cfg,
            &[("PATH", &path), ("XDG_STATE_HOME", &state)],
        );
        World { d, dir, _smi: smi }
    }

    async fn up(o: Opts<'_>) -> World {
        let w = World::new(o);
        w.d.wait_healthz(Duration::from_secs(20)).await;
        if !o.external {
            w.healthy().await;
        }
        w
    }

    async fn status(&self) -> Value {
        reqwest::get(self.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn healthy(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let s = self.status().await;
            if s["runtime"]["health"] == "healthy" {
                return;
            }
            assert!(Instant::now() < end, "never healthy: {s}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_lazyllama"));
        c.arg("--config")
            .arg(self.d.config_path())
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", self.d.runtime_dir())
            .env("XDG_STATE_HOME", self.dir.0.join("state"))
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn spawn_cli(&self, args: &[&str]) -> Child {
        self.command(args).spawn().unwrap()
    }

    /// The CLI's exit code and its one JSON value.
    fn json(&self, args: &[&str]) -> (i32, Value) {
        let o = self.cli(args);
        (o.status.code().unwrap(), parse(&o, &self.d))
    }

    fn apply_p1(&self) {
        let (code, v) = self.json(&["profile", "apply", "P1", "--json"]);
        assert_eq!(code, 0, "{v}\n{}", self.d.log());
    }

    /// The runtime's own processes and its guard. The daemon's `--help` and `--version` queries
    /// of a build run the same executable, but they are not a runtime.
    fn tree(&self, bin: &Path) -> Vec<u32> {
        let runs = format!("{} ", bin.display());
        live_with_marker(&runs)
            .iter()
            .map(|p| p.pid)
            // one read: a process that has just ended has no command line, and is not counted
            .filter(|&pid| {
                let line = cmdline(pid);
                line.contains(&runs) && !is_query(&line, bin)
            })
            .collect()
    }

    fn events(&self, runtime: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.0.join(format!("{runtime}.jsonl")))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn count(&self, runtime: &str, kind: &str, path: &str) -> usize {
        self.events(runtime)
            .iter()
            .filter(|e| e["kind"] == kind && (path.is_empty() || e["path"] == path))
            .count()
    }

    async fn wait_count(&self, runtime: &str, path: &str, n: usize) {
        let end = Instant::now() + Duration::from_secs(30);
        while self.count(runtime, "request", path) < n {
            assert!(
                Instant::now() < end,
                "no {path} on {runtime}\n{}",
                self.d.log()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn gone(&self, bin: &Path) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.tree(bin).is_empty() {
            assert!(Instant::now() < end, "{} still runs", bin.display());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The main runtime runs again with `P1` loaded: a second process that was told to load it.
    async fn restored(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if self.count("main", "argv", "") == 2
                && self.count("main", "request", "/models/load") == 2
            {
                break;
            }
            assert!(Instant::now() < end, "never restored\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        self.healthy().await;
        assert!(!self.tree(&self.main_bin()).is_empty());
    }

    fn records(&self) -> Vec<Value> {
        let mut names: Vec<PathBuf> = std::fs::read_dir(self.records_dir())
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        names.sort();
        names
            .iter()
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap())
            .collect()
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.d.config_path()).unwrap()
    }

    fn validate_ok(&self) {
        let (code, v) = self.json(&["runtime", "validate", "cand", "--json"]);
        assert_eq!(code, 0, "{v}\n{}", self.d.log());
        assert_eq!(v["pass"], true, "{v}");
    }

    fn promote_refused(&self, says: &str) -> String {
        let before = self.config_text();
        let (code, v) = self.json(&["runtime", "promote", "cand", "--to", "main", "--json"]);
        assert_eq!(code, 5, "{v}");
        assert_eq!(v["error"], "VALIDATION_REQUIRED", "{v}");
        let msg = v["message"].as_str().unwrap().to_string();
        assert!(msg.contains(says), "{msg}");
        assert_eq!(self.config_text(), before, "the config file changed");
        msg
    }
}

/// Whether this command line is one of the daemon's queries of the build `bin`.
fn is_query(line: &str, bin: &Path) -> bool {
    ["--help", "--version"]
        .iter()
        .any(|flag| line == format!("{} {flag} ", bin.display()))
}

/// A build's help file that answers a reader only when the test says so.
struct HeldHelp {
    path: PathBuf,
    text: Vec<u8>,
    answered: Vec<u32>,
}

impl HeldHelp {
    fn over(path: PathBuf) -> Self {
        let text = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        HeldHelp {
            path,
            text,
            answered: Vec::new(),
        }
    }

    /// Answer the process `pid`, once, if it waits for the file. A FIFO opens for writing
    /// without blocking only when a reader has it open.
    fn answer(&mut self, pid: u32) {
        if self.answered.contains(&pid) {
            return;
        }
        let nonblocking = rustix::fs::OFlags::NONBLOCK.bits() as i32;
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(nonblocking)
            .open(&self.path);
        if let Ok(mut writer) = writer {
            // the text is smaller than a pipe's buffer
            writer.write_all(&self.text).unwrap();
            self.answered.push(pid);
        }
    }
}

fn parse(o: &Output, d: &DaemonProc) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON value ({e}): {}\nstderr: {}\n{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr),
            d.log()
        )
    })
}

fn chat_fault(body: &str) -> String {
    format!("[routes.\"POST /v1/chat/completions\"]\n{body}\n")
}

/// Verifies: REQ-RT-012/AC1, REQ-RT-012/AC2, REQ-CLI-001/AC1, REQ-CLI-002/AC1
///
/// `validate` runs a scratch start, one chat, and stores a record with the fingerprint, the
/// model hash, the resolved profile and the hardware; then the main runtime is back with the
/// model it held.
#[tokio::test]
async fn validate_stores_record_with_fingerprint() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    assert_eq!(v["pass"], true, "{v}");
    assert_eq!(v["runtime"], "cand");
    assert_eq!(v["profile"], "P1");
    assert_eq!(v["restored"], "restored", "{v}");
    assert_eq!(v["restore_error"], Value::Null);
    assert!(v["note"].as_str().unwrap().contains("not stability"), "{v}");

    let records = w.records();
    assert_eq!(records.len(), 1);
    let r = &records[0];
    assert_eq!(r["runtime"], "cand");
    assert_eq!(r["pass"], true);
    assert_eq!(r["binary_sha256"], sha(&w.cand_bin()));
    let libs = r["fingerprint"]["libs"]["value"].to_string();
    for lib in [IMPL_LIB, COMMON_LIB] {
        assert!(libs.contains(lib), "{libs}");
    }
    assert!(libs.contains(&sha(&w.dir.0.join("cand").join(IMPL_LIB))));
    let source = r["fingerprint"]["libs"]["source"].as_str().unwrap();
    assert!(source.contains("libmtmd*"), "{source}");
    let ids = r["evidence_ids"].as_array().unwrap();
    for id in ["smoke:health", "smoke:model_ready", "smoke:chat_stream"] {
        assert!(ids.iter().any(|i| i == id), "{id}: {ids:?}");
    }
    assert!(r["at"].as_str().unwrap().contains('T'));
    assert_eq!(r["model"]["sha256"], sha(&w.model()));
    assert_eq!(r["resolved"]["profile"], "P1");
    let build = &r["resolved"]["fingerprint"];
    assert_eq!(build["server_sha256"]["value"], sha(&w.cand_bin()), "{r}");
    assert_eq!(build["commit"], r["fingerprint"]["commit"], "{r}");
    assert!(r["resolved"]["env"]["FAKE_SCENARIO"].is_string());
    assert_eq!(r["hardware"]["gpu"]["value"], "Fake GPU");
    assert_eq!(r["hardware"]["driver_version"]["value"], Value::Null);
    assert!(r["hardware"]["driver_version"]["reason"].is_string());

    let file = std::fs::read_dir(w.records_dir())
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);

    w.restored().await;
    w.gone(&w.cand_bin()).await;
    // the scratch runtime was on loopback, on a port of its own
    let argv = w
        .events("cand")
        .into_iter()
        .find(|e| e["kind"] == "argv")
        .unwrap();
    let argv: Vec<String> = serde_json::from_value(argv["argv"].clone()).unwrap();
    let at = |f: &str| argv[argv.iter().position(|a| a == f).unwrap() + 1].clone();
    assert_eq!(at("--host"), "127.0.0.1");
    assert!(
        !w.config_text()
            .contains(&format!("port = {}", at("--port")))
    );
    assert!(at("--models-preset").contains("scratch"), "{argv:?}");
}

/// Verifies: REQ-RT-012/AC2
///
/// A secret-looking env value and the daemon's upstream key are not in the stored record.
#[tokio::test]
async fn the_record_holds_no_secret() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let key = std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/runtime.key")).unwrap();
    let text = std::fs::read_to_string(
        std::fs::read_dir(w.records_dir())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(!text.contains(SECRET), "{text}");
    assert!(!text.contains(key.trim()), "{text}");
    assert!(
        text.contains("HF_TOKEN_FILE"),
        "the name stays, the value does not"
    );
}

/// Verifies: REQ-RT-012/AC1
///
/// One runtime tree at a time: while the candidate runs, no process of the main runtime does.
/// The daemon asks the candidate for its help before it stops the main runtime, and that query
/// is no second tree, however long it takes: here it is held until the test has seen it.
#[tokio::test]
async fn validation_never_runs_two_runtime_trees() {
    let slow = chat_fault("kind = \"chunks\"\nitems = [\"a\", \"b\", \"c\"]\ndelay_ms = 400");
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let mut help = HeldHelp::over(w.dir.0.join("help-cand.txt"));
    let mut child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    let (mut samples_cand, end) = (0, Instant::now() + Duration::from_secs(60));
    let mut queries_beside_main = 0;
    let cand = format!("{} ", w.cand_bin().display());
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "validate never ended\n{}", w.d.log());
        // the processes of the candidate that may be answered in this turn. They are listed
        // before the trees are read, so a query is still held when the trees are judged.
        let waiting = live_with_marker(&cand);
        let (m, c) = (w.tree(&w.main_bin()), w.tree(&w.cand_bin()));
        // read the main tree again: the two reads are not one instant
        if !c.is_empty() {
            samples_cand += 1;
            assert!(
                m.is_empty()
                    || w.tree(&w.main_bin()).is_empty()
                    || w.tree(&w.cand_bin()).is_empty(),
                "two runtime trees: main {m:?}, candidate {c:?}"
            );
        }
        // the queries, then the candidate's own server
        for p in waiting {
            let line = cmdline(p.pid);
            if !line.starts_with(&cand) {
                continue;
            }
            if is_query(&line, &w.cand_bin()) && !m.is_empty() {
                queries_beside_main += 1;
            }
            help.answer(p.pid);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(samples_cand > 0, "the candidate was never seen");
    assert!(
        queries_beside_main > 0,
        "no query ran beside the main runtime"
    );
    w.restored().await;
}

/// Verifies: REQ-RT-012/AC1, REQ-RT-012/AC2
///
/// A smoke test that fails stores a failed record, exits non-zero and restores the main runtime.
#[tokio::test]
async fn a_failed_smoke_test_is_recorded_and_the_runtime_is_restored() {
    let bad = chat_fault("kind = \"status\"\ncode = 500\nbody = \"boom\"");
    let w = World::up(Opts {
        cand_faults: &bad,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 6, "{v}");
    assert_eq!(v["pass"], false, "{v}");
    let records = w.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["pass"], false);
    assert!(
        records[0]["failure"].as_str().unwrap().contains("500"),
        "{}",
        records[0]
    );
    w.restored().await;
    w.gone(&w.cand_bin()).await;
    w.promote_refused("failed");
}

/// Verifies: REQ-RT-012/AC1
///
/// A stream with no text is not a working build: the check reads deltas, never their meaning.
#[tokio::test]
async fn a_stream_without_a_delta_fails() {
    let empty = chat_fault("kind = \"chunks\"\nitems = [\"\"]\ndelay_ms = 0");
    let w = World::up(Opts {
        cand_faults: &empty,
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!((code, &v["pass"]), (6, &Value::Bool(false)), "{v}");
}

/// Verifies: REQ-RT-012/AC1
///
/// The client going away while the smoke test hangs ends the validation: the candidate stops,
/// the main runtime is restored and no record is stored.
#[tokio::test]
async fn a_client_disconnect_restores_the_runtime() {
    let hang = chat_fault("kind = \"hang_before_headers\"");
    let w = World::up(Opts {
        cand_faults: &hang,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let url = w.d.url("/admin/requests");
    let token = std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let read = async || -> Value {
        let ask = reqwest::Client::new().get(&url).bearer_auth(token.trim());
        ask.send().await.unwrap().json().await.unwrap()
    };
    let mark = read().await["stop_mark"].clone();
    assert!(mark.is_string(), "{mark}");
    let mut child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    // a validation is no operator stop: the mark holds, and nothing says "stopped"
    let held = read().await;
    assert_eq!(held["stop_mark"], mark, "{held}");
    assert_eq!(held["stopped"], false, "{held}");
    // the scratch directory holds the run's key: its owner alone reads it (REQ-SEC-006/AC1)
    let scratch = std::fs::read_dir(w.dir.0.join("state/lazyllama/scratch"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&scratch.path()), 0o700);
    assert_eq!(mode(&scratch.path().join("runtime.key")), 0o600);
    child.kill().unwrap();
    child.wait().unwrap();
    w.restored().await;
    w.gone(&w.cand_bin()).await;
    assert!(w.records().is_empty());
}

/// Verifies: REQ-RT-012/AC1
///
/// An operator stop ends the validation and the main runtime stays stopped.
#[tokio::test]
async fn an_operator_stop_ends_validation_and_nothing_is_restored() {
    let hang = chat_fault("kind = \"hang_before_headers\"");
    let w = World::up(Opts {
        cand_faults: &hang,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    let o = w.cli(&["service", "stop", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", w.d.log());
    assert!(
        w.tree(&w.cand_bin()).is_empty(),
        "stop returns after the candidate ended"
    );
    let o = child.wait_with_output().unwrap();
    assert_ne!(o.status.code(), Some(0));
    assert!(
        parse(&o, &w.d)["message"]
            .as_str()
            .unwrap()
            .contains("operator stopped")
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(w.tree(&w.main_bin()).is_empty(), "{}", w.d.log());
    assert_eq!(w.count("main", "argv", ""), 1);
    assert!(w.records().is_empty());
}

/// Verifies: REQ-RT-012/AC1
///
/// A main runtime the operator had stopped stays stopped.
#[tokio::test]
async fn a_stopped_runtime_stays_stopped() {
    let w = World::up(Opts::default()).await;
    assert_eq!(w.cli(&["service", "stop", "--yes"]).status.code(), Some(0));
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    assert_eq!(v["restored"], "not_running", "{v}");
    assert!(w.tree(&w.main_bin()).is_empty());
    assert_eq!(w.count("main", "argv", ""), 1);
}

/// Verifies: REQ-RT-010/AC1
///
/// Validation says first what it does and waits for a running stream.
#[tokio::test]
async fn validate_states_the_change_and_waits_for_streams() {
    let gate = Gate::new();
    let slow = gate.scenario()
        + &chat_fault("kind = \"chunks\"\nitems = [\"a\", \"b\", \"c\", \"d\"]\ndelay_ms = 500");
    let w = World::up(Opts {
        main_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let url = w.d.url("/v1/chat/completions");
    let stream = tokio::spawn(async move {
        reqwest::Client::new()
            .post(url)
            .json(&serde_json::json!({"model": "P1", "stream": true,
                "messages": [{"role": "user", "content": "x"}]}))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    w.wait_count("main", "/v1/chat/completions", 1).await;
    let mut child = w.spawn_cli(&["runtime", "validate", "cand"]);
    // the CLI reads the count before it prints: only then may the stream end
    let (mut text, mut rest) = first_line(child.stdout.take().unwrap()).await;
    gate.release();
    let body = stream.await.unwrap();
    assert!(body.contains("[DONE]"), "the stream was cut: {body}");
    let o = child.wait_with_output().unwrap();
    rest.read_to_string(&mut text).unwrap();
    assert_eq!(o.status.code(), Some(0), "{text}\n{}", w.d.log());
    assert!(text.contains("stopped while"), "{text}");
    assert!(text.contains("1 active"), "{text}");
    assert!(text.contains("not stability"), "{text}");
}

/// Verifies: REQ-RT-012/AC2
///
/// A restore that fails is reported and exits non-zero, also when the build passed.
#[tokio::test]
async fn a_failed_restore_is_reported() {
    let gate = Gate::new();
    let slow =
        gate.scenario() + &chat_fault("kind = \"chunks\"\nitems = [\"a\", \"b\"]\ndelay_ms = 700");
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    std::fs::set_permissions(w.main_bin(), std::fs::Permissions::from_mode(0o644)).unwrap();
    gate.release();
    let o = child.wait_with_output().unwrap();
    let v = parse(&o, &w.d);
    assert_eq!(o.status.code(), Some(1), "{v}\n{}", w.d.log());
    assert_eq!(v["restored"], "failed", "{v}");
    assert!(v["restore_error"].is_string(), "{v}");
}

/// Verifies: REQ-RT-012/AC2
///
/// A record that cannot be stored does not hide a failed restore.
#[tokio::test]
async fn a_lost_record_does_not_hide_a_failed_restore() {
    let gate = Gate::new();
    let slow =
        gate.scenario() + &chat_fault("kind = \"chunks\"\nitems = [\"a\", \"b\"]\ndelay_ms = 700");
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    w.apply_p1();
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    std::fs::set_permissions(w.main_bin(), std::fs::Permissions::from_mode(0o644)).unwrap();
    // a file where the record directory belongs
    std::fs::create_dir_all(w.records_dir().parent().unwrap()).unwrap();
    std::fs::write(w.records_dir(), "").unwrap();
    gate.release();
    let o = child.wait_with_output().unwrap();
    let v = parse(&o, &w.d);
    assert_ne!(o.status.code(), Some(0), "{v}\n{}", w.d.log());
    let msg = v["message"].as_str().unwrap_or_default();
    assert!(msg.contains("record cannot be stored"), "{v}");
    assert!(msg.contains("restore failed"), "{v}");
}

/// Verifies: REQ-RT-012/AC1
///
/// A build that changes while it is validated fails.
#[tokio::test]
async fn a_build_that_changes_during_validation_fails() {
    let gate = Gate::new();
    let slow =
        gate.scenario() + &chat_fault("kind = \"chunks\"\nitems = [\"a\", \"b\"]\ndelay_ms = 700");
    let w = World::up(Opts {
        cand_faults: &slow,
        ..Opts::default()
    })
    .await;
    let child = w.spawn_cli(&["runtime", "validate", "cand", "--json"]);
    w.wait_count("cand", "/v1/chat/completions", 1).await;
    append(&w.dir.0.join("cand").join(IMPL_LIB), b"rebuilt");
    gate.release();
    let o = child.wait_with_output().unwrap();
    let v = parse(&o, &w.d);
    assert_eq!(
        (o.status.code(), &v["pass"]),
        (Some(6), &Value::Bool(false)),
        "{v}"
    );
    assert!(
        w.records()[0]["failure"]
            .as_str()
            .unwrap()
            .contains("changed")
    );
}

/// Verifies: REQ-RT-012/AC1, REQ-CLI-001/AC1
///
/// Verifies: REQ-RT-008/AC2
///
/// An env variable that the help names for an option is judged by the option's listed values.
#[tokio::test]
async fn validate_refuses_an_env_value_that_the_help_does_not_list() {
    let w = World::up(Opts {
        // the build in use does not name the variable, so P1 runs there as before
        extra: "[profiles.P1.process_env]\nLLAMA_ARG_PACE = \"sometimes\"\n",
        cand_help: "--pace [on|off|auto]                     pacing\n\
                    \x20                                       (env: LLAMA_ARG_PACE)\n",
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 5, "{v}");
    let why = v["message"].as_str().unwrap();
    assert!(why.contains("LLAMA_ARG_PACE"), "{v}");
    assert!(!why.contains("sometimes"), "{v}");
    assert_eq!(w.count("cand", "argv", ""), 0);
}

/// What can refuse does so before anything stops: an unknown runtime, or no usable profile.
#[tokio::test]
async fn refusals_leave_the_runtime_running() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    let pids = w.tree(&w.main_bin());
    let (code, v) = w.json(&["runtime", "validate", "nope", "--json"]);
    assert_eq!(
        (code, &v["error"]),
        (5, &Value::from("RUNTIME_NOT_FOUND")),
        "{v}"
    );
    std::fs::remove_file(w.model()).unwrap();
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(code, 5, "{v}");
    assert_eq!(v["error"], "MODEL_NOT_FOUND", "{v}");
    assert!(v["message"].as_str().unwrap().contains("P1"), "{v}");
    assert_eq!(w.tree(&w.main_bin()), pids);
    assert_eq!(w.count("cand", "argv", ""), 0);
    assert!(w.records().is_empty());
}

/// Verifies: REQ-RT-013/AC1
#[tokio::test]
async fn promote_refused_without_record() {
    let w = World::up(Opts::default()).await;
    w.promote_refused("no validation record");
    // a file that is no record never counts, and is named
    let junk = w.records_dir().join("junk.json");
    std::fs::create_dir_all(w.records_dir()).unwrap();
    std::fs::write(&junk, "{}").unwrap();
    let msg = w.promote_refused("no validation record");
    assert!(msg.contains(junk.to_str().unwrap()), "{msg}");
}

/// Verifies: REQ-RT-013/AC1
///
/// The record must match the build as it is now: a changed executable, or a changed library
/// with the same executable, refuses the promotion.
#[tokio::test]
async fn promote_refused_after_hash_change() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let lib = w.dir.0.join("cand").join(COMMON_LIB);
    let original = std::fs::read(&lib).unwrap();
    append(&lib, b"rebuilt");
    w.promote_refused("no validation record");
    std::fs::write(&lib, original).unwrap();
    append(&w.cand_bin(), b"rebuilt");
    w.promote_refused("no validation record");
}

/// Verifies: REQ-RT-013/AC1
///
/// The newest record of a build decides: a later failure revokes the pass. A damaged record
/// that is newer than the pass also refuses, and is named.
#[tokio::test]
async fn a_later_failed_record_revokes_the_pass() {
    let w = World::up(Opts::default()).await;
    w.validate_ok();
    let file = std::fs::read_dir(w.records_dir())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let name = file.file_name().unwrap().to_str().unwrap().to_string();
    let (stamp, rest) = name.split_once('-').unwrap();
    let later = |n: u128| {
        let s: u128 = stamp.parse().unwrap();
        w.records_dir()
            .join(format!("{:0w$}-{rest}", s + n, w = stamp.len()))
    };
    std::fs::write(later(1), "{ not json").unwrap();
    let msg = w.promote_refused("damaged");
    assert!(msg.contains(later(1).to_str().unwrap()), "{msg}");
    std::fs::remove_file(later(1)).unwrap();
    let mut failed: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    failed["pass"] = Value::Bool(false);
    std::fs::write(later(2), failed.to_string()).unwrap();
    w.promote_refused("failed");
}

/// Verifies: REQ-RT-013/AC2, REQ-CFG-012/AC1, REQ-CFG-012/AC2, REQ-CLI-002/AC1
///
/// Promotion rewrites only the target's build keys, keeps the replaced build as `previous`,
/// keeps every other byte, and leaves a backup. The running process is not restarted; `service
/// restart` then starts the promoted build.
#[tokio::test]
async fn promote_is_atomic_with_rollback_pointer() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    w.validate_ok();
    w.restored().await;
    let before = w.config_text();
    let pids = w.tree(&w.main_bin());
    let (code, v) = w.json(&["runtime", "promote", "cand", "--to", "main", "--json"]);
    assert_eq!(code, 0, "{v}\n{}", w.d.log());
    assert_eq!(v["target"], "main");
    assert_eq!(v["binary_sha256"], sha(&w.cand_bin()));
    assert_eq!(v["active"], true, "{v}");
    assert!(
        v["next"].as_str().unwrap().contains("service restart"),
        "{v}"
    );
    assert_eq!(v["env_differs"], true, "{v}");
    assert_eq!(v["reload_error"], Value::Null, "{v}");
    let backup = PathBuf::from(v["backup"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(backup).unwrap(), before);

    let after = w.config_text();
    let (old, new) = (w.main_bin(), w.cand_bin());
    let previous = format!("\n[runtimes.main.previous]\nserver = {}\n", q(&old));
    assert!(after.contains(&previous), "{after}");
    let undone = after.replace(&previous, "").replacen(
        &format!("server = {} # where it lives", q(&new)),
        &format!("server = {} # where it lives", q(&old)),
        1,
    );
    assert_eq!(undone, before, "something else changed:\n{after}");
    assert_eq!(
        w.tree(&w.main_bin()),
        pids,
        "promotion restarted the runtime"
    );

    // `runtime use` changes nothing for the active runtime; `service restart` starts the build
    let cand_starts = w.count("main", "argv", "");
    let o = w.cli(&["service", "restart"]);
    assert_eq!(o.status.code(), Some(0), "{}", w.d.log());
    w.healthy().await;
    assert!(!w.tree(&w.cand_bin()).is_empty(), "{}", w.d.log());
    assert!(w.tree(&w.main_bin()).is_empty());
    assert_eq!(w.count("main", "argv", ""), cand_starts + 1);
}

/// Verifies: REQ-RT-013/AC2
///
/// `previous` is one level deep, and promoting the build the target already has changes nothing,
/// so the rollback pointer stays.
#[tokio::test]
async fn a_second_promotion_keeps_one_level_and_names_bad_requests() {
    let w = World::up(Opts::default()).await;
    let (code, v) = w.json(&["runtime", "promote", "cand", "--to", "cand", "--json"]);
    assert_eq!(
        (code, &v["error"]),
        (5, &Value::from("CONFIG_INVALID")),
        "{v}"
    );
    let (code, v) = w.json(&["runtime", "promote", "nope", "--to", "main", "--json"]);
    assert_eq!(
        (code, &v["error"]),
        (5, &Value::from("RUNTIME_NOT_FOUND")),
        "{v}"
    );
    w.validate_ok();
    let promote = ["runtime", "promote", "cand", "--to", "main", "--json"];
    let (code, v) = w.json(&promote);
    assert_eq!((code, &v["changed"]), (0, &Value::Bool(true)), "{v}");
    let once = w.config_text();
    let (code, v) = w.json(&promote);
    assert_eq!((code, &v["changed"]), (0, &Value::Bool(false)), "{v}");
    assert_eq!(v["previous"], Value::Null, "{v}");
    assert_eq!(
        w.config_text(),
        once,
        "the rollback pointer was overwritten"
    );
    assert_eq!(once.matches("previous]").count(), 1, "{once}");
    let previous = format!("[runtimes.main.previous]\nserver = {}\n", q(&w.main_bin()));
    assert!(once.contains(&previous), "{once}");
}

/// Verifies: REQ-RT-019/AC2, REQ-RT-013/AC1
///
/// External mode: systemd owns the runtime, so `validate` is refused; `promote` is a config
/// edit and follows the same record rule.
#[tokio::test]
async fn external_mode_refuses_validate_and_guards_promote() {
    let w = World::up(Opts {
        external: true,
        ..Opts::default()
    })
    .await;
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(
        (code, &v["error"]),
        (5, &Value::from("ENDPOINT_NOT_SUPPORTED")),
        "{v}"
    );
    assert!(
        v["message"].as_str().unwrap().contains("external mode"),
        "{v}"
    );
    w.promote_refused("no validation record");
    assert_eq!(w.count("cand", "argv", ""), 0);
}

/// Verifies: REQ-RT-011/AC1
///
/// No source file runs git, cmake or make.
#[test]
fn src_runs_no_build_tools() {
    let o = Command::new("git")
        .args(["grep", "-nE", "\"(git|cmake|make)\"", "--", "src/"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert_eq!(
        o.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&o.stdout)
    );
}

/// Verifies: REQ-RT-012/AC1
///
/// The candidate's own profile is used before another runtime's, and the oracle refuses it
/// before anything stops, as `profile apply` does.
#[tokio::test]
async fn the_oracle_refusal_comes_before_anything_stops() {
    let big = "[profiles.BIG]\nruntime = \"cand\"\nmodel = \"MODEL\"\nest_vram_gb = 100.0\n\
               est_ram_gb = 1.0\n";
    let model = ShortDir::new("cm");
    let gguf = model.0.join("big.gguf");
    std::fs::write(&gguf, [b"GGUF".as_slice(), &[0u8; 28]].concat()).unwrap();
    let extra = big.replace("MODEL", &gguf.display().to_string());
    let w = World::up(Opts {
        extra: &extra,
        ..Opts::default()
    })
    .await;
    let pids = w.tree(&w.main_bin());
    let (code, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(
        (code, &v["error"]),
        (5, &Value::from("ORACLE_REJECTED")),
        "{v}"
    );
    assert!(v["message"].as_str().unwrap().contains("BIG"), "{v}");
    assert_eq!(w.tree(&w.main_bin()), pids);
    assert_eq!(w.count("cand", "argv", ""), 0);
}

/// An `Instances` with no runtime of its own and the scratch spec of a fake router at `server`.
fn scratch_rig(
    dir: &Path,
    server: &Path,
) -> (
    std::sync::Arc<lazyllama::runtime::instances::Instances>,
    lazyllama::runtime::scratch::Scratch,
) {
    use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
    use lazyllama::runtime::backend::Backend;
    use lazyllama::runtime::instances::{Instances, MainCfg};
    use lazyllama::runtime::llama_cpp::LlamaCpp;
    use lazyllama::runtime::process::Spawner;
    use lazyllama::runtime::scratch::Scratch;
    use lazyllama::runtime::smoke::Limits;

    std::fs::copy(fake_bin(), server).unwrap();
    std::fs::write(
        dir.join("llama-server.scenario.toml"),
        "[[models]]\nid = \"M\"\n",
    )
    .unwrap();
    let shared = Shared::new(
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 1,
            ram_total_gb: 1.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        },
        RuntimeModeName::Managed,
    );
    let cfg =
        lazyllama::config::parse_v2("schema_version = 2\n", Path::new("/c/config.toml"), &|_| {
            None
        })
        .unwrap();
    let inst = Instances::new(
        cfg,
        Default::default(),
        Vec::new(),
        MainCfg {
            port: free_port(),
            router_ini: None,
            state_dir: dir.join("state"),
            key_file: dir.join("key"),
            api_key: "k".into(),
        },
        shared,
    )
    .unwrap();
    let backend = LlamaCpp::new(
        "c",
        server.to_path_buf(),
        PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
        Spawner::start().unwrap(),
        200,
    )
    .unwrap();
    let backend: std::sync::Arc<dyn Backend> = std::sync::Arc::new(backend);
    let (env, _) = lazyllama::runtime::resolved::effective_env(
        &lazyllama::config::parse_v2(
            "schema_version = 2\n[runtimes.c]\ntype = \"llama.cpp\"\nserver = \"/x\"\n",
            Path::new("/c/config.toml"),
            &|_| None,
        )
        .unwrap(),
        &[],
        "c",
        None,
    )
    .unwrap();
    let spec = Scratch {
        backend,
        env,
        argv: Box::new(|port| {
            [
                "--port".to_string(),
                port.to_string(),
                "--api-key".into(),
                "k".into(),
            ]
            .into_iter()
            .map(Into::into)
            .collect()
        }),
        router: true,
        model_id: "M".into(),
        key: "k".into(),
        redactor: Default::default(),
        limits: Limits {
            first_byte: Duration::from_secs(20),
            idle: Duration::from_secs(20),
            total: Duration::from_secs(40),
            max_body: 1 << 20,
        },
    };
    (inst, spec)
}

/// Verifies: REQ-RT-012/AC1
///
/// A port that another process holds is not used: the next one is tried, a bounded number of
/// times, and the scratch runtime is gone afterwards.
#[tokio::test]
async fn a_taken_scratch_port_is_tried_again() {
    use lazyllama::runtime::scratch::{self, Abort, Interrupted};

    let dir = ShortDir::new("cp");
    let server = dir.0.join("llama-server");
    let (inst, spec) = scratch_rig(&dir.0, &server);
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = holder.local_addr().unwrap().port();
    let free = free_port();
    let mut picks = vec![free, taken];
    let mut ports: scratch::Ports = Box::new(move || Ok(picks.pop().unwrap()));
    let abort = || {
        let (stop_tx, stop) = tokio::sync::watch::channel(0u64);
        let (alive, gone) = tokio::sync::oneshot::channel();
        (Abort { stop, gone }, stop_tx, alive)
    };
    let (mut a, _stop, _alive) = abort();
    let checks = scratch::run(&inst, &spec, &mut ports, &mut a)
        .await
        .unwrap();
    assert!(checks.iter().all(|c| c.ok), "{checks:?}");
    assert!(checks[0].detail.contains(&free.to_string()), "{checks:?}");
    assert!(live_with_marker(&format!("{} ", server.display())).is_empty());

    let mut ports: scratch::Ports = Box::new(move || Ok(taken));
    let (mut a, _stop, _alive) = abort();
    let e = scratch::run(&inst, &spec, &mut ports, &mut a)
        .await
        .unwrap_err();
    assert!(matches!(e, Interrupted::NoPort(_)), "{e}");
}

/// Verifies: REQ-RT-013/AC1
///
/// The client leaves while the records are read: the promotion that they allow is still written,
/// reloaded and logged, under the edit lock to its end.
#[tokio::test]
async fn a_promotion_finishes_when_the_client_leaves() {
    let w = World::up(Opts::default()).await;
    w.apply_p1();
    w.validate_ok();
    w.restored().await;
    let before = w.config_text();
    // a "record" that is a pipe: reading it waits until the test writes
    let pipe = w.records_dir().join("zz.json");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let call =
        w.d.admin_post(
            "/admin/runtime/promote",
            r#"{"candidate":"cand","target":"main"}"#,
        )
        .await;
    // A non-blocking open for writing succeeds only once the daemon reads the pipe: no thread
    // waits in the kernel, so a daemon that never reads fails the test instead of hanging it.
    let mut open = std::fs::OpenOptions::new();
    let nonblock = rustix::fs::OFlags::NONBLOCK.bits().cast_signed();
    std::os::unix::fs::OpenOptionsExt::custom_flags(open.write(true), nonblock);
    let end = Instant::now() + Duration::from_secs(20);
    let mut writer = loop {
        if let Ok(f) = open.open(&pipe) {
            break f;
        }
        assert!(Instant::now() < end, "never read:\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    call.leave().await;
    std::io::Write::write_all(&mut writer, b"{}").unwrap();
    drop(writer);
    let end = Instant::now() + Duration::from_secs(20);
    while !w.d.log().contains(">>> PROMOTE: cand into main") {
        assert!(Instant::now() < end, "never promoted:\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(w.config_text(), before);
}

/// Verifies: REQ-RT-021/AC2
///
/// The scratch start of a validation is a start too: a `LLAMA_ARG_*` name that the help lists
/// for no option is warned there (INV-03).
#[tokio::test]
async fn the_validation_start_warns_of_an_env_name_the_help_does_not_list() {
    let w = World::up(Opts {
        extra: "[profiles.C]\nruntime = \"cand\"\nmodel = \"@MODEL@\"\nctx_size = 1024\n\
                process_env = { LLAMA_ARG_NO_SUCH_OPTION = \"s3cretvalue\" }\n",
        ..Opts::default()
    })
    .await;
    // whether the check passes is not the point: the candidate is started either way
    let (_, v) = w.json(&["runtime", "validate", "cand", "--json"]);
    assert_eq!(v["profile"], "C", "{v}");
    let log = w.d.log();
    let warned: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("LLAMA_ARG_NO_SUCH_OPTION is not listed"))
        .collect();
    assert_eq!(warned.len(), 1, "{log}");
    assert!(warned[0].contains("\"cand\""), "{}", warned[0]);
    assert!(!warned[0].contains("s3cretvalue"), "{}", warned[0]);
}
