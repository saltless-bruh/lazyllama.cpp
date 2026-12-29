//! Black-box harness: launch the built binary in a pty with a throw-away `$HOME`, start the
//! fake runtime, and talk HTTP to the control port. No sleeps where a poll works.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fake_llama_server::{Fault, Handle, ModelsShape, Scenario};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Process start budget (brief: ≥ 10 s).
pub const START_TIMEOUT: Duration = Duration::from_secs(20);
/// §6 `cancel_propagation_ms`.
pub const CANCEL_PROPAGATION: Duration = Duration::from_millis(1000);
/// How often readiness and recorder polls run.
pub const POLL: Duration = Duration::from_millis(20);
/// The profile every scenario serves.
pub const MODEL: &str = "A";
/// The v1 `control_token` used by every authenticated scenario.
pub const TOKEN: &str = "acceptance-secret-token";

pub fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_lazyllama")
}

/// A free loopback port below the ephemeral range, handed out once in this test process, so
/// that neither a `bind(0)` nor a client socket can take it between selection and use.
pub fn free_port() -> u16 {
    // the first test port: above the live ports 8080 and 8765
    const FIRST: u16 = 10_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let range = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .expect("read the ephemeral port range");
    let ephemeral: u16 = range
        .split_whitespace()
        .next()
        .expect("a low bound")
        .parse()
        .expect("a port number");
    assert!(
        ephemeral > FIRST,
        "no room for test ports: the ephemeral range starts at {ephemeral}"
    );
    let len = u64::from(ephemeral - FIRST);
    // test processes that run at the same time start in different places
    let start = u64::from(std::process::id()) * 100;
    loop {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        assert!(
            n < len,
            "no free test port in {FIRST}..{ephemeral}: all were tried once"
        );
        let port = FIRST + ((start + n) % len) as u16;
        if port_is_free(port) {
            return port;
        }
    }
}

pub fn port_is_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A private directory under the system temp dir, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lazyllama-acceptance-{}-{}-{}",
            std::process::id(),
            n,
            tag
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&p, text).expect("write file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write a fake `nvidia-smi` (12 GB in total, 1 000 MB used) to `<home>/tools` and give the `PATH`
/// that finds it first. A test never asks the host's GPU, and gives one result with and without one.
pub fn path_with_fake_gpu(home: &TempDir) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    let script = "#!/bin/sh\ncase \"$1\" in\n\
        --query-gpu=memory.used) echo 1000;;\n\
        --query-gpu=memory.total) echo 12288;;\n\
        --query-gpu=name,memory.total) echo 'Fake GPU, 12288';;\n\
        --query-gpu=memory.used,*) echo '1000, 40, 50.0, 170.0, 5, 3, 30, 1800, 7000';;\n\
        esac\n";
    // once per home: a running daemon can be executing the file
    if !home.path().join("tools/nvidia-smi").exists() {
        let tool = home.write("tools/nvidia-smi", script);
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let host = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(home.path().join("tools")).chain(std::env::split_paths(&host));
    std::env::join_paths(dirs).expect("PATH")
}

/// A private runtime directory (`$XDG_RUNTIME_DIR`), mode 0700, with a short path: a Unix
/// socket path must stay under 108 bytes, so it lives in `/tmp/sn-<pid>-<n>`, not in the
/// target directory. Removed on drop. A test never inherits the real `$XDG_RUNTIME_DIR`.
pub struct RuntimeDir(PathBuf);

impl RuntimeDir {
    pub fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/tmp/sn-{}-{n}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .expect("create runtime dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RuntimeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A schema-v1 config: control port, optional token, router base, and one profile `A`.
pub fn v1_config(control_port: u16, token: Option<&str>, router_base: &str) -> String {
    let token_line = token
        .map(|t| format!("control_token = \"{t}\"\n"))
        .unwrap_or_default();
    format!(
        "control_port = {control_port}\n{token_line}router_base = \"{router_base}\"\n\n\
         [profiles.{MODEL}]\nmodel = \"a.gguf\"\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n"
    )
}

/// Chat scenario: model `A` resident on a legacy-shape router, chat streamed as `items`
/// with `delay_ms` before every piece (and before `data: [DONE]`).
pub fn chat_scenario(items: &[&str], delay_ms: u64) -> Scenario {
    Scenario::default()
        .with_shape(ModelsShape::Legacy)
        .with_model(MODEL, true)
        .with_fault(
            "POST /v1/chat/completions",
            Fault::Chunks {
                items: items.iter().map(|s| s.to_string()).collect(),
                delay_ms,
            },
        )
}

pub fn chat_body(stream: bool) -> serde_json::Value {
    serde_json::json!({
        "model": MODEL,
        "messages": [{"role": "user", "content": "hi"}],
        "stream": stream,
    })
}

/// Bytes captured from the pty, shared with the reader thread.
type Captured = Arc<Mutex<Vec<u8>>>;

/// The binary running in a pty against a throw-away `$HOME`.
pub struct Daemon {
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty>,
    captured: Captured,
    pub control_port: u16,
    _home: TempDir,
    _runtime: RuntimeDir,
}

impl Daemon {
    /// Write `config_toml` to `$HOME/.config/lazyllama/config.toml`, launch the binary in a
    /// pty, and wait until `GET /healthz` answers 200 (or fail with the captured screen).
    pub async fn spawn(config_toml: &str, control_port: u16) -> Daemon {
        let home = TempDir::new("home");
        home.write(".config/lazyllama/config.toml", config_toml);
        let runtime = RuntimeDir::new();

        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut cmd = CommandBuilder::new(binary());
        cmd.arg("daemon");
        cmd.env("HOME", home.path());
        cmd.env("PATH", path_with_fake_gpu(&home));
        cmd.env("XDG_RUNTIME_DIR", runtime.path());
        cmd.env_remove("XDG_CONFIG_HOME");
        cmd.env_remove("SUDO_USER");
        cmd.env("TERM", "xterm-256color");
        cmd.cwd(home.path());
        let child = pty
            .slave
            .spawn_command(cmd)
            .expect("spawn lazyllama in pty");
        drop(pty.slave);

        let captured: Captured = Arc::new(Mutex::new(Vec::new()));
        let mut reader = pty.master.try_clone_reader().expect("pty reader");
        let sink = captured.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .expect("captured lock")
                    .extend_from_slice(&buf[..n]);
            }
        });

        let mut daemon = Daemon {
            child,
            _master: pty.master,
            captured,
            control_port,
            _home: home,
            _runtime: runtime,
        };
        daemon.wait_ready().await;
        daemon
    }

    async fn wait_ready(&mut self) {
        let client = reqwest::Client::new();
        let url = self.url("/healthz");
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "lazyllama exited during startup with {status:?}\n--- pty output ---\n{}",
                    self.screen()
                );
            }
            if let Ok(resp) = client.get(&url).send().await
                && resp.status() == reqwest::StatusCode::OK
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "lazyllama did not answer /healthz on :{} within {START_TIMEOUT:?}\n--- pty output ---\n{}",
                self.control_port,
                self.screen()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.control_port, path)
    }

    /// Everything the binary wrote to the pty so far (lossy UTF-8).
    pub fn screen(&self) -> String {
        String::from_utf8_lossy(&self.captured.lock().expect("captured lock")).into_owned()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Fake runtime + the binary pointed at it, with `control_token = TOKEN`.
pub struct Stack {
    pub fake: Handle,
    pub daemon: Daemon,
    pub client: reqwest::Client,
}

impl Stack {
    pub async fn with_token(scenario: Scenario) -> Stack {
        Self::start(scenario, Some(TOKEN)).await
    }

    pub async fn start(scenario: Scenario, token: Option<&str>) -> Stack {
        let fake = fake_llama_server::spawn(scenario).await;
        let port = free_port();
        let daemon = Daemon::spawn(&v1_config(port, token, &fake.base_url()), port).await;
        Stack {
            fake,
            daemon,
            client: reqwest::Client::new(),
        }
    }

    pub fn url(&self, path: &str) -> String {
        self.daemon.url(path)
    }

    /// `POST /v1/chat/completions` through the proxy with the bearer.
    pub fn chat(&self, stream: bool) -> reqwest::RequestBuilder {
        self.client
            .post(self.url("/v1/chat/completions"))
            .bearer_auth(TOKEN)
            .json(&chat_body(stream))
    }

    /// The same request sent straight to the fake (the upstream truth).
    pub fn upstream_chat(&self, stream: bool) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/v1/chat/completions", self.fake.base_url()))
            .json(&chat_body(stream))
    }

    /// Poll the fake's recorder for a `disconnect` event until `budget` elapses.
    pub async fn wait_for_disconnect(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            if !self.fake.recorder.of_kind("disconnect").is_empty() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

/// One body chunk as the client saw it, with its arrival time.
pub struct Arrival {
    pub at: Instant,
    pub bytes: Vec<u8>,
}

/// Read a response body chunk by chunk, timestamping every arrival.
pub async fn read_arrivals(mut resp: reqwest::Response) -> Vec<Arrival> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.expect("read body chunk") {
        out.push(Arrival {
            at: Instant::now(),
            bytes: chunk.to_vec(),
        });
    }
    out
}

pub fn concat(arrivals: &[Arrival]) -> Vec<u8> {
    arrivals
        .iter()
        .flat_map(|a| a.bytes.iter().copied())
        .collect()
}

/// Run the binary without a pty, stdin closed, and wait for it to exit (or kill it at the
/// timeout). Returns the exit status with captured stdout and stderr.
pub fn run_to_exit(args: &[&str], home: &Path, timeout: Duration) -> (ExitStatus, String, String) {
    run_with_runtime_dir(args, home, None, timeout)
}

/// [`run_to_exit`] with an explicit `$XDG_RUNTIME_DIR` (`None`: the variable is unset, so a
/// test never reaches the real runtime directory).
pub fn run_with_runtime_dir(
    args: &[&str],
    home: &Path,
    runtime_dir: Option<&Path>,
    timeout: Duration,
) -> (ExitStatus, String, String) {
    let mut command = Command::new(binary());
    command
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("SUDO_USER");
    match runtime_dir {
        Some(dir) => command.env("XDG_RUNTIME_DIR", dir),
        None => command.env_remove("XDG_RUNTIME_DIR"),
    };
    let mut child = command
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lazyllama");
    // Drain both pipes on threads so a chatty child can never block on a full pipe.
    let stdout = drain(child.stdout.take().expect("stdout pipe"));
    let stderr = drain(child.stderr.take().expect("stderr pipe"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                break child.wait().expect("wait after kill");
            }
            None => std::thread::sleep(POLL),
        }
    };
    let stdout = stdout.join().expect("stdout thread");
    let stderr = stderr.join().expect("stderr thread");
    (status, stdout, stderr)
}

/// Run the binary with exactly `envs` as its environment (nothing inherited), stdin closed,
/// and wait for it to exit (or kill it at the timeout). G4 uses this so no ambient `FAKE_*`,
/// `LLAMA_ARG_*`, or `XDG_*` variable of the test runner reaches the binary.
pub fn run_with_env(
    args: &[&str],
    envs: &[(String, String)],
    cwd: &Path,
    timeout: Duration,
) -> (ExitStatus, String, String) {
    let mut command = Command::new(binary());
    command.args(args).env_clear().envs(envs.iter().cloned());
    let mut child = command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lazyllama");
    let stdout = drain(child.stdout.take().expect("stdout pipe"));
    let stderr = drain(child.stderr.take().expect("stderr pipe"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                break child.wait().expect("wait after kill");
            }
            None => std::thread::sleep(POLL),
        }
    };
    let stdout = stdout.join().expect("stdout thread");
    let stderr = stderr.join().expect("stderr thread");
    (status, stdout, stderr)
}

fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = pipe.read_to_string(&mut text);
        text
    })
}

// ---------------------------------------------------------------------------------------
// G3: a headless daemon that owns a managed runtime, TUI clients in a pty, process tree checks.
// ---------------------------------------------------------------------------------------

/// REQ-SVC-002/AC1: a managed runtime tree must be gone this long after its daemon exits.
pub const ORPHAN_BUDGET: Duration = Duration::from_secs(2);

/// The `daemon_state` values (REQ-DMN-007/AC1).
pub const DAEMON_STATES: [&str; 6] = [
    "STARTING",
    "MODEL_LOADING",
    "READY",
    "DEGRADED",
    "OOM_RECOVERY",
    "CRASHED",
];

/// Path of the `fake-llama-server` binary, built on first use. The acceptance target depends
/// on the fake's library only, so the binary may not exist yet when the tests start.
pub fn fake_server_bin() -> &'static Path {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let exe = std::env::current_exe().expect("current exe");
        // target/<profile>/deps/acceptance-<hash>
        let profile_dir = exe.parent().and_then(Path::parent).expect("profile dir");
        let target_dir = profile_dir.parent().expect("target dir");
        let mut build = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        build
            .args([
                "build",
                "-p",
                "fake-llama-server",
                "--locked",
                "--target-dir",
            ])
            .arg(target_dir)
            .current_dir(env!("CARGO_MANIFEST_DIR"));
        if profile_dir.file_name().is_some_and(|n| n == "release") {
            build.arg("--release");
        }
        let status = build
            .status()
            .expect("run cargo build for fake-llama-server");
        assert!(status.success(), "cargo build -p fake-llama-server failed");
        let bin = profile_dir.join("fake-llama-server");
        assert!(bin.exists(), "{} was not built", bin.display());
        bin
    })
}

/// What the fake runtime does in a managed-mode scenario.
pub struct Spec {
    pub items: Vec<String>,
    pub delay_ms: u64,
    pub fork_worker: bool,
}

impl Spec {
    /// `count` distinct chat pieces (`tok00`, `tok01`, ...), `delay_ms` before each.
    pub fn slow_stream(count: usize, delay_ms: u64) -> Self {
        Self {
            items: (0..count).map(|i| format!("tok{i:02}")).collect(),
            delay_ms,
            fork_worker: false,
        }
    }

    pub fn with_worker(mut self) -> Self {
        self.fork_worker = true;
        self
    }

    fn scenario_toml(&self) -> String {
        let items = serde_json::to_string(&self.items).expect("items json");
        format!(
            "models_shape = \"legacy\"\nfork_worker = {}\n\n[[models]]\nid = \"{MODEL}\"\nloaded = true\n\n\
             [routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = {items}\ndelay_ms = {}\n",
            self.fork_worker, self.delay_ms
        )
    }
}

/// Everything on disk for one managed-mode daemon: a throw-away `$HOME` with the config, the
/// preset file, the scenario file, and a private `$XDG_RUNTIME_DIR`. Nothing is started yet.
pub struct Site {
    pub home: TempDir,
    pub xdg: RuntimeDir,
    pub control_port: u16,
    pub runtime_port: u16,
    /// The preset file path. It is unique per test and appears on the runtime's command line
    /// (`--models-preset <router_ini>`), so it identifies the runtime tree in `/proc`.
    pub marker: String,
    pub spec: Spec,
}

impl Site {
    pub fn new(spec: Spec) -> Site {
        let home = TempDir::new("g3home");
        let control_port = free_port();
        let mut runtime_port = free_port();
        while runtime_port == control_port {
            runtime_port = free_port();
        }
        let router_ini = home.write("router.ini", &format!("[{MODEL}]\nmodel = a.gguf\n"));
        let config = format!(
            "control_port = {control_port}\nport = {runtime_port}\n\
             llama_server = \"{}\"\nrouter_ini = \"{}\"\nruntime_process_mode = \"managed\"\n\n\
             [profiles.{MODEL}]\nmodel = \"a.gguf\"\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n",
            fake_server_bin().display(),
            router_ini.display()
        );
        home.write(".config/lazyllama/config.toml", &config);
        home.write("scenario.toml", &spec.scenario_toml());
        Site {
            home,
            xdg: RuntimeDir::new(),
            control_port,
            runtime_port,
            marker: router_ini.display().to_string(),
            spec,
        }
    }

    /// `setsid lazyllama daemon </dev/null`, stdout and stderr to files, no pty.
    pub async fn launch(self) -> Headless {
        let out = std::fs::File::create(self.home.path().join("daemon.out")).expect("stdout file");
        let err = std::fs::File::create(self.home.path().join("daemon.err")).expect("stderr file");
        let child = Command::new("setsid")
            .arg(binary())
            .arg("daemon")
            .env("HOME", self.home.path())
            .env("PATH", path_with_fake_gpu(&self.home))
            .env("XDG_RUNTIME_DIR", self.xdg.path())
            .env("FAKE_SCENARIO", self.home.path().join("scenario.toml"))
            .env("FAKE_RECORD", self.home.path().join("fake.jsonl"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("SUDO_USER")
            .current_dir(self.home.path())
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .expect("spawn `setsid lazyllama daemon`");
        let mut daemon = Headless {
            child,
            reaped: false,
            site: self,
            client: reqwest::Client::new(),
        };
        daemon.wait_ready().await;
        daemon
    }

    /// Run `lazyllama <args>` with this site's `$HOME` and `$XDG_RUNTIME_DIR`, off the async
    /// runtime's threads.
    pub async fn cli(&self, args: &[&str]) -> (ExitStatus, String, String) {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let home = self.home.path().to_path_buf();
        let xdg = self.xdg.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            run_with_runtime_dir(&args, &home, Some(&xdg), Duration::from_secs(20))
        })
        .await
        .expect("cli thread")
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.control_port, path)
    }
}

/// The daemon, launched headless. Dropping it kills the daemon and any runtime process left
/// from this test, by exact PID.
pub struct Headless {
    child: std::process::Child,
    reaped: bool,
    pub site: Site,
    pub client: reqwest::Client,
}

impl Headless {
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn url(&self, path: &str) -> String {
        self.site.url(path)
    }

    /// The daemon's stdout and stderr so far, for failure messages.
    pub fn logs(&self) -> String {
        let read =
            |n: &str| std::fs::read_to_string(self.site.home.path().join(n)).unwrap_or_default();
        format!(
            "--- daemon stdout ---\n{}\n--- daemon stderr ---\n{}",
            read("daemon.out"),
            read("daemon.err")
        )
    }

    async fn wait_ready(&mut self) {
        let url = self.url("/healthz");
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.reaped = true;
                panic!(
                    "`lazyllama daemon` exited during startup with {status:?}\n{}",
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
                self.site.control_port,
                self.logs()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// `GET /v1/status` as JSON (the daemon has no `control_token`, so no bearer is needed).
    pub async fn status(&self) -> serde_json::Value {
        let resp = self
            .client
            .get(self.url("/v1/status"))
            .send()
            .await
            .expect("GET /v1/status");
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "{}", self.logs());
        resp.json().await.expect("/v1/status body is JSON")
    }

    /// `daemon_state` from `GET /v1/status`, checked to be one of [`DAEMON_STATES`].
    pub async fn state(&self) -> String {
        let status = self.status().await;
        let state = status["daemon_state"]
            .as_str()
            .unwrap_or_else(|| panic!("/v1/status has no string `daemon_state`: {status}"))
            .to_string();
        assert!(
            DAEMON_STATES.contains(&state.as_str()),
            "unknown daemon_state {state:?}"
        );
        state
    }

    /// Wait until the runtime tree exists: the router (child of the daemon) and, when the
    /// scenario forks one, the worker (child of the router).
    pub async fn wait_runtime(&self) -> RuntimeTree {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(tree) = self.runtime_tree()
                && (!self.site.spec.fork_worker || tree.worker.is_some())
            {
                return tree;
            }
            assert!(
                Instant::now() < deadline,
                "no runtime process tree (fork_worker = {}) for {} within {START_TIMEOUT:?}\n{}",
                self.site.spec.fork_worker,
                self.site.marker,
                self.logs()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    fn runtime_tree(&self) -> Option<RuntimeTree> {
        let procs = procs_with_cmdline(&self.site.marker);
        let router = procs.iter().find(|p| p.ppid == self.pid())?.clone();
        let worker = procs.iter().find(|p| p.ppid == router.pid).cloned();
        Some(RuntimeTree { router, worker })
    }

    /// SIGKILL the daemon, by its exact PID, and reap it.
    pub fn sigkill(&mut self) {
        signal(self.pid(), rustix::process::Signal::KILL);
        let _ = self.child.wait();
        self.reaped = true;
    }

    /// SIGTERM the daemon and wait (bounded) for it to exit. Returns whether it did.
    pub async fn sigterm_and_wait(&mut self, budget: Duration) -> bool {
        signal(self.pid(), rustix::process::Signal::TERM);
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                self.reaped = true;
                return true;
            }
            tokio::time::sleep(POLL).await;
        }
        false
    }
}

impl Drop for Headless {
    fn drop(&mut self) {
        if !self.reaped {
            signal(self.child.id(), rustix::process::Signal::KILL);
            let _ = self.child.wait();
        }
        for p in procs_with_cmdline(&self.site.marker) {
            signal(p.pid, rustix::process::Signal::KILL);
        }
    }
}

/// The processes of one managed runtime.
#[derive(Clone, Debug)]
pub struct RuntimeTree {
    pub router: Proc,
    pub worker: Option<Proc>,
}

impl RuntimeTree {
    /// Every PID that must be gone once the daemon is gone: the router, the worker, and every
    /// process in their process groups that is alive when this is called.
    pub fn members(&self) -> Vec<u32> {
        let mut groups = vec![self.router.pgrp];
        groups.extend(self.worker.iter().map(|w| w.pgrp));
        let mut pids = vec![self.router.pid];
        pids.extend(self.worker.iter().map(|w| w.pid));
        pids.extend(
            all_procs()
                .into_iter()
                .filter(|p| groups.contains(&p.pgrp))
                .map(|p| p.pid),
        );
        pids.sort_unstable();
        pids.dedup();
        pids
    }
}

/// Send `sig` to exactly `pid` (INV-09). A vanished PID is not an error.
pub fn signal(pid: u32, sig: rustix::process::Signal) {
    let raw = i32::try_from(pid).expect("pid fits i32");
    if let Some(pid) = rustix::process::Pid::from_raw(raw) {
        let _ = rustix::process::kill_process(pid, sig);
    }
}

/// The fields of `/proc/<pid>/stat` the tests read.
#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    pub state: char,
    pub ppid: u32,
    pub pgrp: u32,
    pub session: u32,
    pub tty_nr: i64,
}

pub fn proc_stat(pid: u32) -> Option<Proc> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = text.rsplit_once(") ")?.1.split(' ');
    Some(Proc {
        pid,
        state: fields.next()?.chars().next()?,
        ppid: fields.next()?.parse().ok()?,
        pgrp: fields.next()?.parse().ok()?,
        session: fields.next()?.parse().ok()?,
        tty_nr: fields.next()?.parse().ok()?,
    })
}

/// Every live (not zombie) process.
pub fn all_procs() -> Vec<Proc> {
    std::fs::read_dir("/proc")
        .expect("read /proc")
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(proc_stat)
        .filter(|p| p.state != 'Z')
        .collect()
}

pub fn is_alive(pid: u32) -> bool {
    proc_stat(pid).is_some_and(|p| p.state != 'Z')
}

pub fn cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default()
}

/// Live processes whose command line contains `marker`.
pub fn procs_with_cmdline(marker: &str) -> Vec<Proc> {
    all_procs()
        .into_iter()
        .filter(|p| cmdline(p.pid).contains(marker))
        .collect()
}

/// Live processes whose working directory is `dir` or below it.
pub fn procs_with_cwd_under(dir: &Path) -> Vec<Proc> {
    all_procs()
        .into_iter()
        .filter(|p| {
            std::fs::read_link(format!("/proc/{}/cwd", p.pid)).is_ok_and(|c| c.starts_with(dir))
        })
        .collect()
}

/// Poll until none of `pids` is alive; the time it took, or the survivors at the deadline.
pub async fn wait_all_gone(pids: &[u32], budget: Duration) -> Result<Duration, Vec<String>> {
    let start = Instant::now();
    loop {
        let alive: Vec<u32> = pids.iter().copied().filter(|p| is_alive(*p)).collect();
        if alive.is_empty() {
            return Ok(start.elapsed());
        }
        if start.elapsed() >= budget {
            return Err(alive
                .into_iter()
                .map(|p| format!("{p}: {}", cmdline(p)))
                .collect());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A chat stream the test reads in the background. The first chunk has arrived when this exists.
pub struct ChatStream {
    reader: tokio::task::JoinHandle<Vec<u8>>,
}

impl ChatStream {
    /// `POST /v1/chat/completions` with `stream: true`; returns once the first chunk arrived.
    pub async fn open(daemon: &Headless) -> ChatStream {
        let mut resp = chat_response(daemon).await;
        let first = resp
            .chunk()
            .await
            .expect("first chunk")
            .expect("body has a first chunk");
        let reader = tokio::spawn(async move {
            let mut body = first.to_vec();
            while let Ok(Some(chunk)) = resp.chunk().await {
                body.extend_from_slice(&chunk);
            }
            body
        });
        ChatStream { reader }
    }

    pub fn in_flight(&self) -> bool {
        !self.reader.is_finished()
    }

    /// Wait (bounded) for the end of the body and return all of it.
    pub async fn finish(self, budget: Duration) -> Vec<u8> {
        tokio::time::timeout(budget, self.reader)
            .await
            .expect("stream did not end in time")
            .expect("stream reader task")
    }
}

/// Send the streaming chat request and return as soon as the response headers arrive.
pub async fn chat_response(daemon: &Headless) -> reqwest::Response {
    let resp = daemon
        .client
        .post(daemon.url("/v1/chat/completions"))
        .json(&chat_body(true))
        .send()
        .await
        .expect("chat request answered");
    assert_eq!(resp.status(), reqwest::StatusCode::OK, "{}", daemon.logs());
    resp
}

/// Assert that `body` is the whole stream of `items`: every piece, in order, then `[DONE]`.
pub fn assert_complete_stream(body: &[u8], items: &[String]) {
    let text = String::from_utf8_lossy(body);
    let mut from = 0;
    for item in items {
        let needle = format!("\"content\":\"{item}\"");
        let at = text[from..].find(&needle).unwrap_or_else(|| {
            panic!("piece {item} missing or out of order in the stream:\n{text}")
        });
        from += at + needle.len();
    }
    assert!(
        text[from..].contains("data: [DONE]"),
        "stream does not end with [DONE]:\n{text}"
    );
}

/// `lazyllama tui` in a pty, with the daemon's `$HOME` and `$XDG_RUNTIME_DIR`.
pub struct Tui {
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty>,
    writer: Box<dyn std::io::Write + Send>,
    captured: Captured,
    reaped: bool,
}

impl Tui {
    pub fn spawn(site: &Site) -> Tui {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut cmd = CommandBuilder::new(binary());
        cmd.arg("tui");
        cmd.env("HOME", site.home.path());
        cmd.env("XDG_RUNTIME_DIR", site.xdg.path());
        cmd.env_remove("XDG_CONFIG_HOME");
        cmd.env_remove("SUDO_USER");
        cmd.env("TERM", "xterm-256color");
        cmd.cwd(site.home.path());
        let child = pty
            .slave
            .spawn_command(cmd)
            .expect("spawn lazyllama tui in pty");
        drop(pty.slave);
        let captured: Captured = Arc::new(Mutex::new(Vec::new()));
        let mut reader = pty.master.try_clone_reader().expect("pty reader");
        let sink = captured.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock()
                    .expect("captured lock")
                    .extend_from_slice(&buf[..n]);
            }
        });
        let writer = pty.master.take_writer().expect("pty writer");
        Tui {
            child,
            _master: pty.master,
            writer,
            captured,
            reaped: false,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.process_id().expect("tui pid")
    }

    pub fn screen(&self) -> String {
        String::from_utf8_lossy(&self.captured.lock().expect("captured lock")).into_owned()
    }

    /// Wait until the TUI drew something (it is running and attached to the terminal).
    pub async fn wait_drawn(&mut self) {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.reaped = true;
                panic!(
                    "tui exited during startup with {status:?}\n--- pty output ---\n{}",
                    self.screen()
                );
            }
            if !self.captured.lock().expect("captured lock").is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "tui drew nothing within {START_TIMEOUT:?}"
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Press `q` (again every 500 ms, in case the first press came before the input loop
    /// ran) and wait for the TUI to exit. Returns whether it exited with status 0.
    pub async fn quit(&mut self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        let mut next_press = Instant::now();
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.reaped = true;
                return status.success();
            }
            assert!(
                Instant::now() < deadline,
                "tui did not exit within {budget:?} after `q`\n--- pty output ---\n{}",
                self.screen()
            );
            if Instant::now() >= next_press {
                let _ = self.writer.write_all(b"q");
                let _ = self.writer.flush();
                next_press = Instant::now() + Duration::from_millis(500);
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// SIGKILL the TUI by its exact PID and reap it.
    pub fn sigkill(&mut self) {
        signal(self.pid(), rustix::process::Signal::KILL);
        let _ = self.child.wait();
        self.reaped = true;
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Headless {
    /// After a client went away: the daemon is alive and answers, `daemon_state` is
    /// `state_before`, and the runtime router is the same live process as in `tree`.
    pub async fn assert_unaffected(&self, tree: &RuntimeTree, state_before: &str) {
        assert!(is_alive(self.pid()), "the daemon died\n{}", self.logs());
        assert_eq!(
            self.state().await,
            state_before,
            "daemon_state changed\n{}",
            self.logs()
        );
        assert!(
            is_alive(tree.router.pid),
            "the runtime PID {} is gone\n{}",
            tree.router.pid,
            self.logs()
        );
        let now = self
            .runtime_tree()
            .unwrap_or_else(|| panic!("no runtime child of the daemon any more\n{}", self.logs()));
        assert_eq!(
            now.router.pid,
            tree.router.pid,
            "the runtime was replaced\n{}",
            self.logs()
        );
    }
}
