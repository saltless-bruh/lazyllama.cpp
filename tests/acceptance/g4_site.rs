//! G4 support (no tests here): two fake runtimes built from one `fake-llama-server` binary, a
//! v2 config writer, a hermetic daemon launcher, a CLI runner, and record-file readers.
//!
//! Isolation: every daemon and CLI call gets an empty environment plus `PATH`, a throw-away
//! `HOME`, `XDG_RUNTIME_DIR`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and
//! `XDG_CACHE_HOME`. No path outside the throw-away directories is read or written.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::harness::{
    POLL, RuntimeDir, START_TIMEOUT, TempDir, fake_server_bin, free_port, is_alive,
    procs_with_cmdline, run_with_env, signal,
};

/// Body the helper's `/v1/embeddings` route returns. The doubled spaces and the odd key order
/// make a re-serializing proxy fail a byte comparison.
pub const EMBED_BODY: &str = "{\"object\":\"list\",  \"model\":\"embed\",\"data\":[{\"object\":\"embedding\",\"index\":0,\"embedding\":[0.25,-0.5,1.0e-3]}],  \"usage\":{\"total_tokens\":3,\"prompt_tokens\":3},\"x_marker\":\"byte  exact\"}";

/// Content pieces every chat scenario streams.
pub const PIECES: [&str; 3] = ["alpha", "beta", "gamma"];

/// TOML basic-string literal for `s`.
pub fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

pub fn qp(p: &Path) -> String {
    q(&p.display().to_string())
}

/// A tiny file that starts with the GGUF magic (REQ-CFG-006: a model must exist and be GGUF).
pub fn gguf(path: &Path) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("create model dir");
    }
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&[0u8; 28]);
    std::fs::write(path, bytes).expect("write gguf stand-in");
}

/// Lowercase hex SHA-256 of a file, from `sha256sum` (no crate needed).
pub fn sha256_of(path: &Path) -> String {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .expect("run sha256sum");
    assert!(out.status.success(), "sha256sum failed");
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .expect("sha256sum prints a digest")
        .to_string()
}

fn fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(name)
}

/// One fake runtime on disk: a copy of the fake binary named `llama-server` in its own
/// directory, its help and version text, its scenario, and its record file.
pub struct RtDir {
    pub dir: PathBuf,
    pub server: PathBuf,
    pub record: PathBuf,
    pub scenario: PathBuf,
    pub help: PathBuf,
    pub version: PathBuf,
}

impl RtDir {
    /// `fixture` is `fake-a` or `fake-b` (the help and version text). `pad` appends a few
    /// bytes to the copied binary so its SHA-256 differs from every other copy.
    pub fn new(root: &Path, dirname: &str, fixture: &str, pad: bool, models: &[&str]) -> RtDir {
        let dir = root.join(dirname);
        std::fs::create_dir_all(&dir).expect("create runtime dir");
        let server = dir.join("llama-server");
        std::fs::copy(fake_server_bin(), &server).expect("copy fake-llama-server");
        if pad {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&server)
                .expect("open copy");
            f.write_all(b"\nlazyllama-g4-padding\n").expect("pad copy");
        }
        let rt = RtDir {
            help: dir.join("help.txt"),
            version: dir.join("version.txt"),
            record: dir.join("record.jsonl"),
            scenario: dir.join("scenario.toml"),
            server,
            dir,
        };
        let from = fixture_dir(fixture);
        std::fs::copy(from.join("help.txt"), &rt.help).expect("copy help fixture");
        std::fs::copy(from.join("version.txt"), &rt.version).expect("copy version fixture");
        std::fs::write(&rt.record, "").expect("create record file");
        std::fs::write(&rt.scenario, scenario_toml(models)).expect("write scenario");
        rt
    }

    /// The `[runtimes.<id>.env]` inline table: every `FAKE_*` variable (REQ-RT-021).
    pub fn env_table(&self) -> String {
        format!(
            "{{ FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}, FAKE_SCENARIO = {}, FAKE_RECORD = {} }}",
            qp(&self.help),
            qp(&self.version),
            qp(&self.scenario),
            qp(&self.record)
        )
    }

    /// Copy help, version, scenario and record next to the binary under the names the fake
    /// reads when a variable is unset (`<exe>.help.txt`, ...): for configs without an `env`
    /// table (a v1 file, or its migration).
    pub fn into_sidecar(self) -> RtDir {
        let name = "llama-server";
        let side = |suffix: &str| self.dir.join(format!("{name}.{suffix}"));
        std::fs::copy(&self.help, side("help.txt")).expect("sidecar help");
        std::fs::copy(&self.version, side("version.txt")).expect("sidecar version");
        std::fs::copy(&self.scenario, side("scenario.toml")).expect("sidecar scenario");
        std::fs::write(side("record.jsonl"), "").expect("sidecar record");
        RtDir {
            record: side("record.jsonl"),
            ..self
        }
    }

    /// Every JSON line the fake wrote to its record file.
    pub fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// One entry per fake process that started (`pid`, `argv`), oldest first. The fake does
    /// not record `--help` or `--version` runs.
    pub fn starts(&self) -> Vec<(u32, Vec<String>)> {
        self.events()
            .into_iter()
            .filter(|e| e["kind"] == "argv")
            .map(|e| {
                let pid = e["pid"].as_u64().unwrap_or(0) as u32;
                let argv = e["argv"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|v| v.as_str().unwrap_or("").to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                (pid, argv)
            })
            .collect()
    }

    /// Starts of the main (router or single-model) process: not a helper role.
    pub fn main_starts(&self) -> Vec<(u32, Vec<String>)> {
        self.starts()
            .into_iter()
            .filter(|(_, a)| !a.iter().any(|x| x == "--embedding" || x == "--rerank"))
            .collect()
    }

    /// Starts of helper processes (`--embedding` or `--rerank` in argv).
    pub fn helper_starts(&self) -> Vec<(u32, Vec<String>)> {
        self.starts()
            .into_iter()
            .filter(|(_, a)| a.iter().any(|x| x == "--embedding" || x == "--rerank"))
            .collect()
    }

    /// The env record of the fake process `pid`.
    pub fn env_of(&self, pid: u32) -> Option<serde_json::Map<String, Value>> {
        self.events()
            .into_iter()
            .find(|e| e["kind"] == "env" && e["pid"].as_u64() == Some(u64::from(pid)))
            .and_then(|e| e["env"].as_object().cloned())
    }

    /// Recorded requests whose path is `path`.
    pub fn requests(&self, path: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["kind"] == "request" && e["path"] == path)
            .collect()
    }

    /// Poll until the main process has started `n` times in total (or panic at the deadline).
    pub async fn wait_main_starts(&self, n: usize, what: &str) -> Vec<(u32, Vec<String>)> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let starts = self.main_starts();
            if starts.len() >= n {
                return starts;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: the runtime did not start (argv records: {}) within {START_TIMEOUT:?}",
                starts.len()
            );
            tokio::time::sleep(POLL).await;
        }
    }
}

fn scenario_toml(models: &[&str]) -> String {
    let mut out = String::new();
    for m in models {
        out.push_str(&format!("[[models]]\nid = {}\nloaded = false\n\n", q(m)));
    }
    let items: Vec<String> = PIECES.iter().map(|p| q(p)).collect();
    out.push_str(&format!(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = [{}]\ndelay_ms = 30\n\n",
        items.join(", ")
    ));
    out.push_str(&format!(
        "[routes.\"POST /v1/embeddings\"]\nkind = \"status\"\ncode = 200\nbody = {}\n",
        q(EMBED_BODY)
    ));
    out
}

/// What a CLI run printed.
pub struct Out {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    /// The one JSON object the command printed: stdout, else stderr.
    pub fn json(&self) -> Value {
        for text in [&self.stdout, &self.stderr] {
            if let Ok(v) = serde_json::from_str::<Value>(text.trim())
                && v.is_object()
            {
                return v;
            }
            if let Some(v) = text
                .lines()
                .find_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
                .filter(Value::is_object)
            {
                return v;
            }
        }
        panic!(
            "the command printed no JSON object\nexit: {:?}\nstdout: {:?}\nstderr: {:?}",
            self.code(),
            self.stdout,
            self.stderr
        );
    }

    pub fn text(&self) -> String {
        format!(
            "exit {:?}\nstdout: {}\nstderr: {}",
            self.code(),
            self.stdout,
            self.stderr
        )
    }
}

/// Throw-away directories and the config path for one test.
pub struct G4Site {
    pub home: TempDir,
    pub xdg: RuntimeDir,
    pub config: PathBuf,
    pub control_port: u16,
    pub upstream_port: u16,
    pub helper_port: u16,
}

impl G4Site {
    pub fn new(tag: &str) -> G4Site {
        let home = TempDir::new(tag);
        let mut ports = Vec::new();
        while ports.len() < 3 {
            let p = free_port();
            if !ports.contains(&p) {
                ports.push(p);
            }
        }
        for sub in ["state", "data", "cache", "xdgconfig"] {
            std::fs::create_dir_all(home.path().join(sub)).expect("create xdg dir");
        }
        let config = home.path().join("etc").join("config.toml");
        std::fs::create_dir_all(config.parent().expect("config dir")).expect("create etc");
        G4Site {
            xdg: RuntimeDir::new(),
            config,
            control_port: ports[0],
            upstream_port: ports[1],
            helper_port: ports[2],
            home,
        }
    }

    pub fn root(&self) -> &Path {
        self.home.path()
    }

    pub fn model(&self, name: &str) -> PathBuf {
        let p = self.root().join("models").join(name);
        gguf(&p);
        p
    }

    pub fn write_config(&self, text: &str) {
        std::fs::write(&self.config, text).expect("write config");
    }

    pub fn config_bytes(&self) -> Vec<u8> {
        std::fs::read(&self.config).expect("read config")
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root().join("state")
    }

    fn env(&self, extra: &[(&str, &str)]) -> Vec<(String, String)> {
        let root = self.root();
        let mut env = vec![
            (
                "PATH".to_string(),
                crate::harness::path_with_fake_gpu(&self.home)
                    .into_string()
                    .expect("PATH is UTF-8"),
            ),
            ("HOME".into(), root.display().to_string()),
            (
                "XDG_RUNTIME_DIR".into(),
                self.xdg.path().display().to_string(),
            ),
            (
                "XDG_STATE_HOME".into(),
                root.join("state").display().to_string(),
            ),
            (
                "XDG_DATA_HOME".into(),
                root.join("data").display().to_string(),
            ),
            (
                "XDG_CACHE_HOME".into(),
                root.join("cache").display().to_string(),
            ),
            (
                "XDG_CONFIG_HOME".into(),
                root.join("xdgconfig").display().to_string(),
            ),
            ("TERM".into(), "xterm-256color".into()),
        ];
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        env
    }

    /// `lazyllama --config <config> <args>` with the isolated environment.
    pub async fn cli(&self, args: &[&str]) -> Out {
        let mut full: Vec<String> = vec!["--config".into(), self.config.display().to_string()];
        full.extend(args.iter().map(|a| a.to_string()));
        let env = self.env(&[]);
        let cwd = self.root().to_path_buf();
        let (status, stdout, stderr) = tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = full.iter().map(String::as_str).collect();
            run_with_env(&args, &env, &cwd, Duration::from_secs(60))
        })
        .await
        .expect("cli thread");
        Out {
            status,
            stdout,
            stderr,
        }
    }

    /// Start `lazyllama --config <config> daemon` and wait until `/healthz` answers. `extra`
    /// variables go into the daemon's own environment only.
    pub async fn launch(&self, extra: &[(&str, &str)]) -> G4Daemon {
        let out = std::fs::File::create(self.root().join("daemon.out")).expect("stdout file");
        let err = std::fs::File::create(self.root().join("daemon.err")).expect("stderr file");
        let child = Command::new("setsid")
            .arg(crate::harness::binary())
            .arg("--config")
            .arg(&self.config)
            .arg("daemon")
            .env_clear()
            .envs(self.env(extra))
            .current_dir(self.root())
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .expect("spawn `setsid lazyllama daemon`");
        let mut daemon = G4Daemon {
            child,
            reaped: false,
            marker: format!("{}/", self.root().display()),
            logs: (
                self.root().join("daemon.out"),
                self.root().join("daemon.err"),
            ),
            control_port: self.control_port,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .expect("http client"),
        };
        daemon.wait_ready().await;
        daemon
    }
}

/// The daemon process. Dropping it signals the daemon and every process whose command line
/// lies under the test's throw-away directory, by exact PID (INV-09).
pub struct G4Daemon {
    child: std::process::Child,
    reaped: bool,
    marker: String,
    logs: (PathBuf, PathBuf),
    pub control_port: u16,
    pub client: reqwest::Client,
}

impl G4Daemon {
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.control_port)
    }

    pub fn logs(&self) -> String {
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        format!(
            "--- daemon stdout ---\n{}\n--- daemon stderr ---\n{}",
            read(&self.logs.0),
            read(&self.logs.1)
        )
    }

    async fn wait_ready(&mut self) {
        let url = self.url("/healthz");
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.reaped = true;
                panic!(
                    "`lazyllama daemon` exited during startup with {status:?} (exit code {:?})\n{}",
                    status.code(),
                    self.logs()
                );
            }
            if let Ok(resp) = self.client.get(&url).send().await
                && resp.status() == reqwest::StatusCode::OK
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "daemon did not answer /healthz on :{} within {START_TIMEOUT:?}\n{}",
                self.control_port,
                self.logs()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    pub async fn status(&self) -> Value {
        let resp = self
            .client
            .get(self.url("/v1/status"))
            .send()
            .await
            .expect("GET /v1/status");
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "{}", self.logs());
        resp.json().await.expect("/v1/status body is JSON")
    }

    /// `POST /v1/chat/completions`: (status, body bytes).
    pub async fn chat(&self, model: &str, stream: bool) -> (u16, Vec<u8>) {
        let resp = self
            .client
            .post(self.url("/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": "hi"}],
                "stream": stream,
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("chat request failed: {e}\n{}", self.logs()));
        let code = resp.status().as_u16();
        let body = resp.bytes().await.expect("chat body").to_vec();
        (code, body)
    }

    /// Poll `/v1/status` until `helpers.<id>.pid` is a live process; return that PID.
    pub async fn wait_helper(&self, id: &str) -> u32 {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let status = self.status().await;
            if let Some(pid) = status["helpers"][id]["pid"].as_u64()
                && is_alive(pid as u32)
            {
                return pid as u32;
            }
            assert!(
                Instant::now() < deadline,
                "/v1/status.helpers.{id}.pid never became a live process within {START_TIMEOUT:?}: {status}\n{}",
                self.logs()
            );
            tokio::time::sleep(POLL).await;
        }
    }
}

impl Drop for G4Daemon {
    fn drop(&mut self) {
        if !self.reaped {
            signal(self.child.id(), rustix::process::Signal::KILL);
            let _ = self.child.wait();
        }
        for p in procs_with_cmdline(&self.marker) {
            signal(p.pid, rustix::process::Signal::KILL);
        }
    }
}

/// Two fake runtimes, a v2 config naming them, and the isolated directories.
pub struct World {
    pub site: G4Site,
    pub a: RtDir,
    pub b: RtDir,
}

/// What a [`World`] config contains beyond the two runtimes and profiles `A_STD` (on the
/// first runtime) and `B_STD` (on the second).
#[derive(Default, Clone, Copy)]
pub struct Opts {
    /// The first runtime uses `fake-b` help and the second `fake-a`: the ids say nothing.
    pub swap_help: bool,
    /// `[profiles.B_MOE]` on the second runtime with `n_cpu_moe = 3`.
    pub moe_profile: bool,
    /// `[helpers.embed]` (embedding) on the first runtime.
    pub helper: bool,
}

impl World {
    pub fn new(tag: &str, id_a: &str, id_b: &str, opts: Opts) -> World {
        let site = G4Site::new(tag);
        let models = ["A_STD", "B_STD", "B_MOE"];
        let (fa, fb) = if opts.swap_help {
            ("fake-b", "fake-a")
        } else {
            ("fake-a", "fake-b")
        };
        let a = RtDir::new(site.root(), &format!("rt-{id_a}"), fa, false, &models);
        let b = RtDir::new(site.root(), &format!("rt-{id_b}"), fb, true, &models);
        let m_a = site.model("a.gguf");
        let m_b = site.model("b.gguf");
        let m_e = site.model("embed.gguf");
        let mut cfg = format!(
            "schema_version = 2\n\n[daemon]\nport = {}\ndefault_runtime = {}\n\n\
             [security]\nrequire_auth = false\n\n[upstream]\nport = {}\n\n",
            site.control_port,
            q(id_a),
            site.upstream_port
        );
        for (id, rt) in [(id_a, &a), (id_b, &b)] {
            cfg.push_str(&format!(
                "[runtimes.{}]\ntype = \"llama.cpp\"\nserver = {}\nenv = {}\n\n",
                q(id),
                qp(&rt.server),
                rt.env_table()
            ));
        }
        cfg.push_str(&format!(
            "[profiles.A_STD]\nruntime = {}\nmodel = {}\nctx_size = 4096\nserve = true\n\n\
             [profiles.B_STD]\nruntime = {}\nmodel = {}\nctx_size = 4096\nserve = true\n\n",
            q(id_a),
            qp(&m_a),
            q(id_b),
            qp(&m_b)
        ));
        if opts.moe_profile {
            cfg.push_str(&format!(
                "[profiles.B_MOE]\nruntime = {}\nmodel = {}\nctx_size = 4096\nn_cpu_moe = 3\nserve = true\n\n",
                q(id_b),
                qp(&m_b)
            ));
        }
        if opts.helper {
            cfg.push_str(&format!(
                "[helpers.embed]\nrole = \"embedding\"\nruntime = {}\nmodel = {}\nport = {}\n",
                q(id_a),
                qp(&m_e),
                site.helper_port
            ));
        }
        site.write_config(&cfg);
        World { site, a, b }
    }

    /// Start the daemon with a poisoned `FAKE_SCENARIO` in its own env: a runtime that
    /// inherits it exits at once, so a hermetic env (REQ-RT-021) is part of every run.
    pub async fn launch(&self) -> G4Daemon {
        let daemon = self
            .site
            .launch(&[(
                "FAKE_SCENARIO",
                "/nonexistent/g4-leaked-from-the-daemon.toml",
            )])
            .await;
        self.a.wait_main_starts(1, "default runtime").await;
        daemon
    }
}

/// `capabilities` of runtime `id` in `runtime list --json`: name -> present.
pub fn capability_map(list: &Value, id: &str) -> std::collections::BTreeMap<String, bool> {
    let rt = runtime_entry(list, id);
    rt["capabilities"]
        .as_object()
        .unwrap_or_else(|| panic!("runtime {id} has no capabilities object: {rt}"))
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v["present"]
                    .as_bool()
                    .unwrap_or_else(|| panic!("capability {k} of {id} has no bool `present`: {v}")),
            )
        })
        .collect()
}

pub fn runtime_entry<'a>(list: &'a Value, id: &str) -> &'a Value {
    list["runtimes"]
        .as_array()
        .unwrap_or_else(|| panic!("`runtime list --json` has no `runtimes` array: {list}"))
        .iter()
        .find(|r| r["id"] == id)
        .unwrap_or_else(|| panic!("runtime {id:?} is not in `runtime list --json`: {list}"))
}

/// Parsed INI: section name -> key -> value. Comment lines (`;`, `#`) and inline `;`
/// comments are dropped, names and values trimmed, key and section case kept.
pub fn parse_ini(
    text: &str,
) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    let mut out: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        Default::default();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            out.entry(section.clone()).or_default();
        } else if let Some((k, v)) = line.split_once('=') {
            let v = v.split_once(" ;").map_or(v, |(head, _)| head);
            out.entry(section.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}
