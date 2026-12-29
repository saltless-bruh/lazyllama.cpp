//! A real `lazyllama daemon` process for daemon integration tests: throw-away `HOME`, a private
//! short `XDG_RUNTIME_DIR`, output to a file, killed on drop. Never the real runtime dir, and
//! never the host's GPU: without its own `PATH` the daemon gets a fake `nvidia-smi`.
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// The first test port. It is above the live ports 8080 and 8765, so the range holds neither.
const FIRST_TEST_PORT: u16 = 10_000;

/// A free loopback port below the ephemeral range, handed out once in this test process: the
/// port is released before the daemon binds it, and in that time no `bind(0)` (the fake's own
/// listener) and no client socket can take it.
pub fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let ephemeral: u16 = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        ephemeral > FIRST_TEST_PORT,
        "no room for test ports: the ephemeral range starts at {ephemeral}"
    );
    let len = usize::from(ephemeral - FIRST_TEST_PORT);
    // test processes that run at the same time start in different places
    let start = std::process::id() as usize * 100;
    loop {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            n < len,
            "no free test port in {FIRST_TEST_PORT}..{ephemeral}: all were tried once"
        );
        let p = FIRST_TEST_PORT + ((start + n) % len) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
}

/// Wait up to `budget` for `child` to exit.
pub fn wait_exit(child: &mut Child, budget: Duration) -> Option<ExitStatus> {
    let end = Instant::now() + budget;
    while Instant::now() < end {
        if let Ok(Some(s)) = child.try_wait() {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// A short private dir (a socket path must stay under 108 bytes), removed on drop.
pub struct ShortDir(pub PathBuf);

impl ShortDir {
    pub fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let p = PathBuf::from(format!("/tmp/snt-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        ShortDir(p)
    }
}

impl Drop for ShortDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct DaemonProc {
    pub child: Child,
    /// When the first daemon process was spawned: a start-up time counts from here.
    pub spawned: Instant,
    pub control_port: u16,
    pub home: ShortDir,
    pub run: ShortDir,
    log: PathBuf,
    env: Vec<(String, String)>,
    bin: PathBuf,
    /// Directories that the rig made for this daemon (runtime, fake `nvidia-smi`); removed on drop.
    pub rig_dirs: Vec<ShortDir>,
}

impl DaemonProc {
    /// `setsid lazyllama daemon </dev/null` with `extra` appended to a minimal external-mode config.
    pub fn start_setsid(extra: &str) -> Self {
        Self::start_setsid_on(free_port(), extra)
    }

    pub fn start_setsid_on(control_port: u16, extra: &str) -> Self {
        Self::start_with(control_port, extra, &[])
    }

    /// Start with extra environment variables (e.g. `RUST_LOG`, `FAKE_SCENARIO`).
    pub fn start_with(control_port: u16, extra: &str, env: &[(&str, &str)]) -> Self {
        Self::start_bin(
            PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
            control_port,
            extra,
            env,
        )
    }

    /// As `start_with`, running `bin` (for example a copy that a test later deletes).
    pub fn start_bin(bin: PathBuf, control_port: u16, extra: &str, env: &[(&str, &str)]) -> Self {
        let port_line = if extra.lines().any(|l| l.starts_with("port ")) {
            String::new()
        } else {
            format!("port = {}\n", free_port())
        };
        let config = format!(
            "control_port = {control_port}\n{port_line}service_name = \"lazyllama-test-none\"\n{extra}\n"
        );
        Self::start_text(bin, control_port, &config, env)
    }

    /// Start with `config` as the whole `config.toml` (for example a v2 file).
    pub fn start_config(control_port: u16, config: &str, env: &[(&str, &str)]) -> Self {
        Self::start_text(
            PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
            control_port,
            config,
            env,
        )
    }

    /// The config file this daemon (and the CLI of a test) reads.
    pub fn config_path(&self) -> PathBuf {
        self.home.0.join(".config/lazyllama/config.toml")
    }

    fn start_text(bin: PathBuf, control_port: u16, config: &str, env: &[(&str, &str)]) -> Self {
        let home = ShortDir::new("h");
        let run = ShortDir::new("r");
        let cfg_dir = home.0.join(".config/lazyllama");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("config.toml"), config).unwrap();
        let log = home.0.join("daemon.log");
        let mut env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        // Never the host's GPU (CLAUDE.md §10): a fake 12 GB nvidia-smi unless the test brings
        // its own `PATH`.
        let mut rig_dirs = Vec::new();
        if !env.iter().any(|(k, _)| k == "PATH") {
            let smi = super::runtime_rig::fake_nvidia_smi(&[1000]);
            let host = std::env::var("PATH").unwrap_or_default();
            env.push(("PATH".into(), format!("{}:{host}", smi.0.display())));
            rig_dirs.push(smi);
        }
        let spawned = Instant::now();
        let child = spawn(&bin, &home, &run, &log, &env);
        DaemonProc {
            child,
            spawned,
            control_port,
            home,
            run,
            log,
            env,
            bin,
            rig_dirs,
        }
    }

    /// SIGKILL this daemon and start a new one with the same dirs, config and environment.
    pub fn respawn(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        wait_lock_free(&self.run.0.join("lazyllama/daemon.lock"));
        self.child = spawn(&self.bin, &self.home, &self.run, &self.log, &self.env);
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.control_port)
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.run.0
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Poll `/healthz` until it answers or `budget` passes; returns the last status (0 = none).
    pub async fn wait_healthz(&self, budget: Duration) -> u16 {
        let end = Instant::now() + budget;
        while Instant::now() < end {
            if let Ok(r) = reqwest::get(self.url("/healthz")).await {
                return r.status().as_u16();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        0
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

/// Wait until the `flock` of a killed daemon is free. A child that the daemon was starting
/// keeps a duplicate of the lock file until it execs, so the lock can outlive the daemon for a
/// moment; a lock that stays is a failure.
fn wait_lock_free(path: &Path) {
    let file = std::fs::File::open(path).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while let Err(e) = file.try_lock() {
        assert!(Instant::now() < end, "{}: {e}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
    // not left to the close: a fork of another test thread would share the lock until its exec
    file.unlock().unwrap();
}

fn spawn(
    bin: &Path,
    home: &ShortDir,
    run: &ShortDir,
    log: &Path,
    env: &[(String, String)],
) -> Child {
    let out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    // The daemon itself leads a new session: no `setsid` wrapper, so `Child::id()` is always the
    // daemon's PID. The wrapper forks when it is a group leader, and then `kill()` + `wait()`
    // would reap the wrapper while the daemon kept its lock (REQ-DMN-008).
    use std::os::unix::process::CommandExt;
    let mut cmd = Command::new(bin);
    // SAFETY: the closure runs between fork and exec and only makes the setsid syscall
    // (async-signal-safe).
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
    cmd.arg("daemon")
        .env("HOME", &home.0)
        .env("XDG_RUNTIME_DIR", &run.0)
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(out);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.spawn().unwrap()
}

impl Drop for DaemonProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for dir in self.rig_dirs.drain(..) {
            remove_when_unused(dir);
        }
    }
}

/// Remove `dir` once no process runs from it (the guard ends the runtime after its daemon).
/// If one is still there after the wait, the directory stays.
fn remove_when_unused(dir: ShortDir) {
    let marker = format!("{}/", dir.0.display());
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let left = super::runtime_rig::live_with_marker(&marker);
        if left.is_empty() {
            return;
        }
        if Instant::now() >= end {
            let pids: Vec<u32> = left.iter().map(|p| p.pid).collect();
            eprintln!("test rig: {marker} stays, still in use by PIDs {pids:?}");
            std::mem::forget(dir);
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// An admin request on a connection of its own, so that a test can leave before the answer.
pub struct AdminCall(tokio::net::TcpStream);

impl DaemonProc {
    pub async fn admin_post(&self, path: &str, body: &str) -> AdminCall {
        use tokio::io::AsyncWriteExt;
        let token =
            std::fs::read_to_string(self.runtime_dir().join("lazyllama/admin.token")).unwrap();
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", self.control_port))
            .await
            .unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            token.trim(),
            body.len()
        );
        s.write_all(request.as_bytes()).await.unwrap();
        AdminCall(s)
    }
}

impl AdminCall {
    /// Disconnect. Returns once the daemon has closed its side too: its handler is dropped then.
    pub async fn leave(mut self) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        self.0.shutdown().await.unwrap();
        let mut answer = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), self.0.read_to_end(&mut answer))
            .await
            .expect("the daemon kept the connection open")
            .unwrap();
        assert!(
            answer.is_empty(),
            "answered before the client left: {}",
            String::from_utf8_lossy(&answer)
        );
    }
}
