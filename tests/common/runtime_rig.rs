//! Managed-mode rig: `fake-llama-server` as `llama_server`, and `/proc` helpers to find the
//! runtime tree by the unique `--models-preset <router_ini>` path on its command line.
use super::daemon_proc::{DaemonProc, free_port};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Build `fake-llama-server` into this target dir once and return its path.
pub fn fake_bin() -> &'static Path {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let exe = std::env::current_exe().unwrap();
        let profile_dir = exe.parent().and_then(Path::parent).unwrap().to_path_buf();
        let target_dir = profile_dir.parent().unwrap().to_path_buf();
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args([
                "build",
                "-p",
                "fake-llama-server",
                "--locked",
                "--target-dir",
            ])
            .arg(&target_dir)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .unwrap();
        assert!(status.success());
        profile_dir.join("fake-llama-server")
    })
}

pub struct Managed {
    pub d: DaemonProc,
    pub runtime_port: u16,
    pub marker: String,
}

/// A managed-mode daemon whose fake runtime plays `scenario_toml`; `extra_env` adds variables.
pub fn start_managed(scenario_toml: &str, extra_env: &[(&str, &str)]) -> Managed {
    start_managed_with(scenario_toml, extra_env, free_port())
}

/// As `start_managed`, with the runtime port chosen by the caller.
pub fn start_managed_on_port(scenario_toml: &str, runtime_port: u16) -> Managed {
    start_managed_with(scenario_toml, &[], runtime_port)
}

/// As `start_managed`, with extra top-level config keys (placed before the profile table).
pub fn start_managed_cfg(scenario_toml: &str, extra_cfg: &str) -> Managed {
    start_managed_full(scenario_toml, &[], free_port(), extra_cfg, None, None, None)
}

/// As `start_managed`, running the daemon from `bin`.
pub fn start_managed_bin(scenario_toml: &str, bin: PathBuf) -> Managed {
    start_managed_full(scenario_toml, &[], free_port(), "", Some(bin), None, None)
}

/// As `start_managed`, with `server` (any executable) as the runtime binary.
pub fn start_managed_server(server: &Path) -> Managed {
    start_managed_full("", &[], free_port(), "", None, None, Some(server))
}

/// As `start_managed`, with a runtime whose `--help` lists `--no-models-autoload`: the daemon
/// then starts the router with the flag, as it does for a current llama.cpp router.
pub fn start_managed_no_autoload(scenario_toml: &str) -> Managed {
    let help = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/fake-a/help.txt"
    ))
    .unwrap();
    start_managed_full(scenario_toml, &[], free_port(), "", None, Some(&help), None)
}

fn start_managed_with(
    scenario_toml: &str,
    extra_env: &[(&str, &str)],
    runtime_port: u16,
) -> Managed {
    start_managed_full(scenario_toml, extra_env, runtime_port, "", None, None, None)
}

fn start_managed_full(
    scenario_toml: &str,
    extra_env: &[(&str, &str)],
    runtime_port: u16,
    extra_cfg: &str,
    bin: Option<PathBuf>,
    help: Option<&str>,
    server_override: Option<&Path>,
) -> Managed {
    let scen_dir = super::daemon_proc::ShortDir::new("s");
    // The runtime's environment is hermetic (REQ-RT-021): `FAKE_*` never reaches it. The fake
    // reads the files beside its own binary instead, so each test has a private copy.
    let server = scen_dir.0.join("fake-llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    std::fs::write(
        scen_dir.0.join("fake-llama-server.scenario.toml"),
        scenario_toml,
    )
    .unwrap();
    std::fs::write(scen_dir.0.join("fake-llama-server.record.jsonl"), "").unwrap();
    if let Some(h) = help {
        std::fs::write(scen_dir.0.join("fake-llama-server.help.txt"), h).unwrap();
    }
    for (k, v) in extra_env.iter().filter(|(k, _)| k.starts_with("FAKE_")) {
        assert!(
            *k == "FAKE_START_DELAY_MS",
            "the managed rig cannot forward {k}: the runtime env is hermetic (REQ-RT-021)"
        );
        std::fs::write(scen_dir.0.join("fake-llama-server.start_delay_ms"), v).unwrap();
    }
    let server = server_override.map_or(server, Path::to_path_buf);
    let ini = scen_dir.0.join("router.ini");
    std::fs::write(&ini, "[A]\nmodel = a.gguf\n").unwrap();
    let marker = ini.display().to_string();
    let extra = format!(
        "{extra_cfg}\nport = {runtime_port}\nllama_server = \"{}\"\nrouter_ini = \"{marker}\"\n\
         runtime_process_mode = \"managed\"\n\n[profiles.A]\nmodel = \"a.gguf\"\n\
         est_vram_gb = 1.0\nest_ram_gb = 1.0\n",
        server.display()
    );
    let env: Vec<(&str, &str)> = extra_env
        .iter()
        .filter(|(k, _)| !k.starts_with("FAKE_"))
        .copied()
        .collect();
    let mut d = match bin {
        Some(b) => DaemonProc::start_bin(b, free_port(), &extra, &env),
        None => DaemonProc::start_with(free_port(), &extra, &env),
    };
    // removed when the daemon is dropped, after its processes have ended
    d.rig_dirs.push(scen_dir);
    Managed {
        d,
        runtime_port,
        marker,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub pgrp: u32,
    pub zombie: bool,
}

pub fn proc_stat(pid: u32) -> Option<Proc> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = text.rsplit_once(") ")?.1.split(' ');
    let state = f.next()?;
    Some(Proc {
        pid,
        zombie: state == "Z" || state == "X",
        ppid: f.next()?.parse().ok()?,
        pgrp: f.next()?.parse().ok()?,
    })
}

pub fn all_procs() -> Vec<Proc> {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(proc_stat)
        .collect()
}

pub fn cmdline(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default()
}

/// Live (non-zombie) processes whose command line carries `marker`.
pub fn live_with_marker(marker: &str) -> Vec<Proc> {
    all_procs()
        .into_iter()
        .filter(|p| !p.zombie && cmdline(p.pid).contains(marker))
        .collect()
}

/// Live processes in process group `pgrp`.
pub fn live_in_group(pgrp: u32) -> Vec<Proc> {
    all_procs()
        .into_iter()
        .filter(|p| !p.zombie && p.pgrp == pgrp)
        .collect()
}

/// A fake `nvidia-smi` on `PATH`: memory.used reads `used_mb` lines in order (last repeats).
pub fn fake_nvidia_smi(used_mb: &[u32]) -> super::daemon_proc::ShortDir {
    let dir = super::daemon_proc::ShortDir::new("n");
    let cnt = dir.0.join("count");
    let mut arms = String::new();
    for (i, v) in used_mb.iter().enumerate() {
        let pat = if i + 1 == used_mb.len() {
            "*".to_string()
        } else {
            (i + 1).to_string()
        };
        arms.push_str(&format!("{pat}) echo {v};; "));
    }
    let script = format!(
        "#!/bin/sh
case \"$1\" in\n\
         --query-gpu=memory.used) n=$(cat {cnt} 2>/dev/null || echo 0); n=$((n+1)); \
         echo $n > {cnt}; case $n in {arms} esac;;\n\
         --query-gpu=name,memory.total) echo 'Fake GPU, 12288';;\n\
         --query-gpu=memory.total) echo 12288;;\n\
         --query-gpu=memory.used,*) echo '1000, 40, 50.0, 170.0, 5, 3, 30, 1800, 7000';;\n\
         *) ;;\nesac\n",
        cnt = cnt.display()
    );
    let bin = dir.0.join("nvidia-smi");
    std::fs::write(&bin, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

/// Decides when a fake's held stream ends (`hold_stream_until`): a test releases it on the
/// condition it waits for, so no stream length races a CLI start.
pub struct Gate(super::daemon_proc::ShortDir);

impl Gate {
    pub fn new() -> Self {
        Gate(super::daemon_proc::ShortDir::new("g"))
    }

    /// The scenario's top-level line; it goes before the first table.
    pub fn scenario(&self) -> String {
        format!("hold_stream_until = \"{}\"\n", self.file().display())
    }

    pub fn release(&self) {
        std::fs::write(self.file(), "").unwrap();
    }

    /// Hold the streams that have not reached their last piece again.
    pub fn hold(&self) {
        std::fs::remove_file(self.file()).unwrap();
    }

    fn file(&self) -> PathBuf {
        self.0.0.join("release")
    }
}

/// The first line a child prints, and the reader of the rest.
pub async fn first_line(
    out: std::process::ChildStdout,
) -> (String, std::io::BufReader<std::process::ChildStdout>) {
    use std::io::BufRead;
    let read = tokio::task::spawn_blocking(move || {
        let mut reader = std::io::BufReader::new(out);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        (line, reader)
    });
    tokio::time::timeout(std::time::Duration::from_secs(60), read)
        .await
        .expect("the CLI printed nothing")
        .unwrap()
}
