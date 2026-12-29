#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.10: runtime switching and scope-aware apply, driven through the real runtime guard
//! against `fake-llama-server` (no mocks of our own code). The library half uses `Instances`
//! directly; the CLI half runs a real daemon and the `lazyllama` binary against it.
mod common;

use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::{Gate, cmdline, fake_bin, first_line, live_with_marker};
use lazyllama::config::{ConfigV2, Env, Profile, RuntimeDef, parse_v2};
use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
use lazyllama::proxy::{InFlight, StatusSource, UpstreamState};
use lazyllama::runtime::backend::{
    Backend, BoxFuture, CapabilityProbeError, Health, Running, StartError, StopError,
};
use lazyllama::runtime::capability::CapabilitySet;
use lazyllama::runtime::env::EffectiveEnv;
use lazyllama::runtime::fingerprint::Fingerprint;
use lazyllama::runtime::instances::{Instances, MainCfg};
use lazyllama::runtime::launch::LaunchSpec;
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::process::Spawner;
use lazyllama::runtime::resolved::ResolvedArgs;
use lazyllama::runtime::switch::{Change, SwitchError, SwitchReport, execute};
use lazyllama::runtime::switch_target::{Prepared, prepare_profile, prepare_runtime};
use lazyllama::runtime::validate::{CapabilityError, ServeMode};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

const KEY: &str = "test-key";

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(rel)
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

struct Rig {
    /// The record directory of `rig_upstream`'s runtime.
    records3: Option<ShortDir>,
    port: u16,
    dir: ShortDir,
    inst: Arc<Instances>,
    shared: Arc<Shared>,
}

fn shared() -> Arc<Shared> {
    Shared::new(
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 4,
            ram_total_gb: 8.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        },
        RuntimeModeName::Managed,
    )
}

const MODELS: &str = "async_unload = true\n\n[[models]]\nid = \"M1\"\n\n[[models]]\nid = \"M2\"\n\n[[models]]\nid = \"E1\"\n\n\
                      [[models]]\nid = \"X1\"\n\n[[models]]\nid = \"X_MOE\"\n";

/// Two runtimes: `r1` (help with the MoE flags) and `r2` (help without them), each with its
/// own record file. `extra` adds profiles.
fn config_text(dir: &Path, extra: &str) -> String {
    let scenario = dir.join("scenario.toml");
    std::fs::write(&scenario, MODELS).unwrap();
    let env = |n: &str, help: &str, more: &str| {
        let rec = dir.join(format!("{n}.jsonl"));
        std::fs::write(&rec, "").unwrap();
        format!(
            "{{ FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}{more} }}",
            q(&scenario),
            q(&rec),
            q(&fixture(&format!("{help}/help.txt"))),
            q(&fixture(&format!("{help}/version.txt"))),
        )
    };
    format!(
        "schema_version = 2\n\n\
         [runtimes.r1]\ntype = \"llama.cpp\"\nserver = {s}\nenv = {e1}\n\n\
         [runtimes.r2]\ntype = \"llama.cpp\"\nserver = {s}\nenv = {e2}\n\n\
         [profiles.M1]\nruntime = \"r1\"\nmodel = \"/m/m1.gguf\"\nctx_size = 4096\n\n\
         [profiles.M2]\nruntime = \"r1\"\nmodel = \"/m/m2.gguf\"\nctx_size = 2048\n\n\
         [profiles.E1]\nruntime = \"r1\"\nmodel = \"/m/e1.gguf\"\nctx_size = 4096\n\
         process_env = {{ GGML_PROFILE_MARK = \"e\" }}\n\n\
         [profiles.X1]\nruntime = \"r2\"\nmodel = \"/m/x1.gguf\"\nctx_size = 1024\n\n{extra}",
        s = q(fake_bin()),
        e1 = env("r1", "fake-a", ""),
        e2 = env("r2", "fake-b", ", GGML_CUDA_FORCE_MMQ = \"1\""),
    )
}

fn parse(text: &str) -> ConfigV2 {
    let env = |k: &str| (k == "HOME").then(|| "/home/t".to_string());
    let e: Env = &env;
    parse_v2(text, Path::new("/cfg/config.toml"), e).unwrap()
}

fn rig_with(extra: &str) -> Rig {
    rig_wrapped(extra, |b| b)
}

/// `rig_with`, each backend passed through `wrap`.
fn rig_wrapped(extra: &str, wrap: impl Fn(Arc<dyn Backend>) -> Arc<dyn Backend>) -> Rig {
    let dir = ShortDir::new("sw");
    let cfg = parse(&config_text(&dir.0, extra));
    let key_file = dir.0.join("runtime.key");
    std::fs::write(&key_file, KEY).unwrap();
    let spawner = Spawner::start().unwrap();
    let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
    for (id, def) in &cfg.runtimes {
        let b = LlamaCpp::new(
            id,
            def.server.clone(),
            PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
            spawner.clone(),
            200,
        )
        .unwrap();
        backends.insert(id.clone(), wrap(Arc::new(b)));
    }
    let port = free_port();
    let status = shared();
    let inst = Instances::new(
        cfg,
        backends,
        vec![("PATH".into(), "/usr/bin:/bin".into())],
        MainCfg {
            port,
            router_ini: None,
            state_dir: dir.0.join("state"),
            key_file,
            api_key: KEY.into(),
        },
        status.clone(),
    )
    .unwrap();
    Rig {
        records3: None,
        port,
        dir,
        inst,
        shared: status,
    }
}

fn rig() -> Rig {
    rig_with("")
}

impl Rig {
    fn records(&self, runtime: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.0.join(format!("{runtime}.jsonl")))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn requests(&self, runtime: &str, path: &str) -> Vec<Value> {
        self.records(runtime)
            .into_iter()
            .filter(|e| e["kind"] == "request" && e["path"] == path)
            .collect()
    }

    fn starts(&self, runtime: &str) -> usize {
        self.records(runtime)
            .iter()
            .filter(|e| e["kind"] == "argv")
            .count()
    }

    async fn up(&self) {
        let mut rx = self.inst.ready_rx();
        tokio::time::timeout(
            Duration::from_secs(20),
            rx.wait_for(|s| *s == UpstreamState::Up),
        )
        .await
        .expect("the runtime never became healthy")
        .unwrap();
    }

    /// Run `p` the way the daemon does: execute, then wait for health.
    async fn run(&self, p: &Prepared, force: bool) -> SwitchReport {
        let r = execute(&self.inst, p, force).await.unwrap();
        self.up().await;
        r
    }

    /// Put `profile` resident from a stopped runtime.
    async fn apply(&self, profile: &str) -> SwitchReport {
        let p = prepare_profile(&self.inst, profile).await.unwrap();
        self.run(&p, false).await
    }

    fn mutate(&self, f: impl FnOnce(&mut ConfigV2)) {
        let mut cfg = (*self.inst.config()).clone();
        f(&mut cfg);
        self.inst.set_config(Arc::new(cfg));
    }

    async fn stop(&self) {
        self.inst.stop_main().await.unwrap();
    }
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit_once(") ").is_some_and(|(_, t)| t.starts_with('Z')))
}

async fn gone(pid: u32) {
    let end = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(Instant::now() < end, "process {pid} is still alive");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Verifies: REQ-RT-010/AC1
///
/// A switch to another runtime waits while a main-runtime stream is active: the running process
/// keeps its PID and the ensure lock is held, so new loads wait behind it. When the stream ends
/// the switch goes on; the old process is gone and the other runtime runs.
#[tokio::test]
async fn switch_waits_for_active_stream() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    let flight = r.inst.in_flight();
    let stream = flight.enter();
    let p = prepare_runtime(&r.inst, "r2").await.unwrap();
    assert_eq!(p.change, Change::RestartProcess);
    let inst = r.inst.clone();
    let task = tokio::spawn(async move { execute(&inst, &p, false).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        !task.is_finished(),
        "the switch did not wait for the stream"
    );
    assert_eq!(
        r.inst.main_pid().await,
        Some(pid1),
        "PID changed while a stream was active"
    );
    assert!(alive(pid1));
    assert_eq!(
        r.starts("r2"),
        0,
        "the other runtime started during the drain"
    );
    assert!(
        r.inst.ensure_lock().try_lock_owned().is_err(),
        "the switch must hold the ensure lock while it waits (DEC-03)"
    );
    drop(stream);
    let rep = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the switch never finished after the stream ended")
        .unwrap()
        .unwrap();
    r.up().await;
    assert_eq!(rep.pid_before, Some(pid1));
    assert_eq!(rep.active_at_start, 1);
    assert_eq!(rep.cancelled, 0);
    assert_ne!(rep.pid_after, Some(pid1));
    gone(pid1).await;
    assert_eq!(r.starts("r2"), 1);
    assert_eq!(r.inst.current_unit().await.unwrap().runtime, "r2");
    assert!(
        r.inst.ensure_lock().try_lock_owned().is_ok(),
        "the lock is released"
    );
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// `force` cancels the active streams: the stream sees its cancel signal, ends, and the switch
/// goes on without waiting for a stream that would never end.
#[tokio::test]
async fn force_cancels_active_streams_and_goes_on() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    let guard = r.inst.in_flight().enter();
    let signal = guard.cancel_signal();
    let stream = tokio::spawn(async move {
        signal.await; // a real stream ends its body here and drops the guard
        drop(guard);
    });
    let p = prepare_runtime(&r.inst, "r2").await.unwrap();
    let rep = tokio::time::timeout(Duration::from_secs(30), execute(&r.inst, &p, true))
        .await
        .expect("a forced switch must not wait for the stream")
        .unwrap();
    stream.await.unwrap();
    r.up().await;
    assert_eq!(rep.cancelled, 1);
    assert_eq!(rep.active_at_start, 1);
    assert_ne!(rep.pid_after, Some(pid1));
    gone(pid1).await;
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// The caller going away while the switch waits (the operator pressed Ctrl-C) changes nothing:
/// the process, its PID and the ensure lock are as they were.
#[tokio::test]
async fn a_cancelled_wait_leaves_the_runtime_as_it_was() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    let stream = r.inst.in_flight().enter();
    let p = prepare_runtime(&r.inst, "r2").await.unwrap();
    let inst = r.inst.clone();
    let task = tokio::spawn(async move { execute(&inst, &p, false).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    task.abort();
    let _ = task.await;
    drop(stream);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(r.inst.main_pid().await, Some(pid1));
    assert!(alive(pid1));
    assert_eq!(r.starts("r2"), 0);
    assert!(
        r.inst.ensure_lock().try_lock_owned().is_ok(),
        "the lock is released"
    );
    r.stop().await;
}

/// Verifies: REQ-PROF-011/AC1
///
/// `process_env` merges over the runtime env: applying a profile whose effective env differs
/// restarts the runtime as a new resident unit (new PID, the env on the new process).
#[tokio::test]
async fn env_change_gives_new_pid() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    let p = prepare_profile(&r.inst, "E1").await.unwrap();
    assert_eq!(
        p.change,
        Change::RestartProcess,
        "another env needs a new process"
    );
    let rep = r.run(&p, false).await;
    let pid2 = r.inst.main_pid().await.unwrap();
    assert_ne!(pid2, pid1);
    assert_eq!(rep.pid_before, Some(pid1));
    assert_eq!(rep.pid_after, Some(pid2));
    gone(pid1).await;
    // the record holds the runtime's own PID, not the guard's: the newest env line is the new process
    let env = r
        .records("r1")
        .into_iter()
        .rfind(|e| e["kind"] == "env")
        .expect("the new process recorded its env");
    assert_eq!(env["env"]["GGML_PROFILE_MARK"], "e", "{env}");
    let unit = r.inst.current_unit().await.unwrap();
    assert_eq!(unit.profile.as_deref(), Some("E1"));
    // the same profile again holds the same env, the same process
    let again = prepare_profile(&r.inst, "E1").await.unwrap();
    assert_eq!(again.change, Change::None);
    r.stop().await;
}

/// Verifies: REQ-PROF-003/AC1
///
/// A model-scope value changes (`ctx_size`): only the model reloads. The PID stays, the router
/// is asked to read the preset again (which unloads the changed model) and to load it, and the
/// preset carries the new value.
#[tokio::test]
async fn model_scope_change_keeps_pid() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    assert_eq!(r.requests("r1", "/models/load").len(), 1);
    r.mutate(|c| {
        c.profiles
            .get_mut("M1")
            .unwrap()
            .params
            .insert("ctx_size".into(), toml::Value::Integer(8192));
    });
    let p = prepare_profile(&r.inst, "M1").await.unwrap();
    assert_eq!(p.change, Change::ReloadModel);
    let rep = r.run(&p, false).await;
    assert_eq!(
        r.inst.main_pid().await,
        Some(pid1),
        "a model reload must keep the PID"
    );
    assert_eq!((rep.pid_before, rep.pid_after), (Some(pid1), Some(pid1)));
    assert!(
        r.records("r1")
            .iter()
            .any(|e| e["kind"] == "request" && e["query"] == "reload=1"),
        "{:?}",
        r.records("r1")
    );
    assert_eq!(r.requests("r1", "/models/load").len(), 2);
    assert_eq!(r.starts("r1"), 1, "no second process started");
    let presets = r.dir.0.join("state/presets");
    let text: String = std::fs::read_dir(&presets)
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert!(
        text.contains("8192"),
        "the preset lacks the new ctx-size:\n{text}"
    );
    // another profile in the same env group is a reload too
    let m2 = prepare_profile(&r.inst, "M2").await.unwrap();
    assert_eq!(m2.change, Change::ReloadModel);
    r.run(&m2, false).await;
    assert_eq!(r.inst.main_pid().await, Some(pid1));
    assert_eq!(r.inst.applied().await.unwrap().0, "M2");
    // and applying what the process holds is no change at all
    assert_eq!(
        prepare_profile(&r.inst, "M2").await.unwrap().change,
        Change::None
    );
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1 (Review Focus 5)
///
/// `runtime use` of the runtime that is active is a no-op: no restart, the same PID, no new
/// start in the runtime's record.
#[tokio::test]
async fn use_of_the_active_runtime_is_a_no_op() {
    let r = rig();
    let unit = r.inst.unit_for("r1", None).unwrap();
    let pid1 = r.inst.start_main(unit).await.unwrap();
    r.up().await;
    let p = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(p.change, Change::None);
    let rep = execute(&r.inst, &p, false).await.unwrap();
    assert_eq!((rep.pid_before, rep.pid_after), (Some(pid1), Some(pid1)));
    assert_eq!(r.inst.main_pid().await, Some(pid1));
    assert_eq!(r.starts("r1"), 1);
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1, REQ-PROF-005/AC1
///
/// A target that cannot run a served profile is refused before anything stops: the typed error
/// names the param, the running process keeps its PID, and the target never starts.
#[tokio::test]
async fn a_refused_switch_leaves_the_running_process_untouched() {
    let moe = "[profiles.X_MOE]\nruntime = \"r2\"\nmodel = \"/m/x.gguf\"\nn_cpu_moe = 3\n";
    let r = rig_with(moe);
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    for refused in [
        prepare_runtime(&r.inst, "r2").await.unwrap_err(),
        prepare_profile(&r.inst, "X_MOE").await.unwrap_err(),
    ] {
        let SwitchError::Capability(e) = refused else {
            panic!("expected a capability refusal, got {refused:?}");
        };
        assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING");
        assert!(e.reasons.join(" ").contains("n_cpu_moe"), "{e}");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r.inst.main_pid().await, Some(pid1));
    assert!(alive(pid1));
    assert_eq!(r.starts("r2"), 0);
    assert!(matches!(
        prepare_profile(&r.inst, "NOPE").await.unwrap_err(),
        SwitchError::UnknownProfile(_)
    ));
    assert!(matches!(
        prepare_runtime(&r.inst, "nope").await.unwrap_err(),
        SwitchError::UnknownRuntime(_)
    ));
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// While the switch holds the ensure lock a waiting request is counted as queued, not active;
/// the counters are what the CLI and the TUI show.
#[tokio::test]
async fn the_counter_separates_active_from_queued() {
    let flight = InFlight::new();
    assert_eq!(flight.counts().active, 0);
    let a = flight.enter();
    let b = flight.queue();
    let c = flight.counts();
    assert_eq!((c.active, c.queued), (1, 1));
    let mut seen = flight.watch_counts();
    assert_eq!(seen.borrow_and_update().queued, 1);
    drop(b);
    drop(a);
    assert_eq!(flight.counts(), Default::default());
    flight.wait_idle().await;
}

// ───────────────────────────── the CLI against a real daemon ─────────────────────────────

use common::DaemonProc;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::process::Output;

const COMMIT: &str = "fa1b2c3456789abcdef0123456789abcdef01234";

struct World {
    d: DaemonProc,
    _dir: ShortDir,
    server1: PathBuf,
    server2: PathBuf,
    record1: PathBuf,
}

fn sha256_hex(p: &Path) -> String {
    Sha256::digest(std::fs::read(p).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn gguf(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut b = b"GGUF".to_vec();
    b.extend_from_slice(&[0u8; 28]);
    std::fs::write(p, b).unwrap();
    p.to_path_buf()
}

/// A daemon over two fake runtimes (`r1` default, with a git tree for its commit; `r2` with a
/// different binary), profiles `M1`, `M2` (one env), `E1`, `E2` (another env), and `extra`.
async fn world(extra: &str) -> World {
    world_with(extra, "").await
}

/// `world` with extra scenario text (route faults) for the fake runtimes.
async fn world_with(extra: &str, faults: &str) -> World {
    world_full("", extra, faults).await
}

/// `world_with` and top-level scenario keys (`top`), which go before the first table.
async fn world_full(top: &str, extra: &str, faults: &str) -> World {
    let dir = ShortDir::new("sd");
    let git = dir.0.join("src/.git");
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(git.join("refs/heads/main"), format!("{COMMIT}\n")).unwrap();
    let mut servers = Vec::new();
    for (n, pad) in [("rt1", false), ("rt2", true)] {
        let d = dir.0.join(n);
        std::fs::create_dir_all(&d).unwrap();
        let s = d.join("llama-server");
        std::fs::copy(fake_bin(), &s).unwrap();
        if pad {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&s).unwrap();
            f.write_all(b"\nlazyllama-switch-padding\n").unwrap();
        }
        servers.push(s);
    }
    let scenario = dir.0.join("scenario.toml");
    let scenario_text = format!("{top}{MODELS}[[models]]\nid = \"E2\"\n\n{faults}");
    std::fs::write(&scenario, scenario_text).unwrap();
    let env = |n: &str, help: &str| {
        let rec = dir.0.join(format!("{n}.jsonl"));
        std::fs::write(&rec, "").unwrap();
        format!(
            "{{ FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {} }}",
            q(&scenario),
            q(&rec),
            q(&fixture(&format!("{help}/help.txt"))),
            q(&fixture(&format!("{help}/version.txt"))),
        )
    };
    let model = |n: &str| q(&gguf(&dir.0.join(format!("models/{n}.gguf"))));
    let est = "est_vram_gb = 0.1\nest_ram_gb = 0.1\n";
    let (control, upstream) = (free_port(), free_port());
    let cfg = format!(
        "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"r1\"\n\n\
         [security]\nrequire_auth = false\n\n[upstream]\nport = {upstream}\n\n\
         [oracle]\nreserve_vram_gb = 0.0\nreserve_ram_gb = 0.0\n\n\
         [runtimes.r1]\ntype = \"llama.cpp\"\nserver = {s1}\nroot = {root}\nenv = {e1}\n\n\
         [runtimes.r2]\ntype = \"llama.cpp\"\nserver = {s2}\nenv = {e2}\n\n\
         [profiles.M1]\nruntime = \"r1\"\nmodel = {m1}\nctx_size = 4096\n{est}\n\
         [profiles.M2]\nruntime = \"r1\"\nmodel = {m2}\nctx_size = 2048\n{est}\n\
         [profiles.E1]\nruntime = \"r1\"\nmodel = {me1}\nctx_size = 4096\n{est}\
         process_env = {{ GGML_PROFILE_MARK = \"e\" }}\n\n\
         [profiles.E2]\nruntime = \"r1\"\nmodel = {me2}\nctx_size = 2048\n{est}\
         process_env = {{ GGML_PROFILE_MARK = \"e\" }}\n\n\
         [profiles.X1]\nruntime = \"r2\"\nmodel = {mx1}\nctx_size = 1024\n{est}\n{extra}",
        s1 = q(&servers[0]),
        s2 = q(&servers[1]),
        root = q(&dir.0.join("src")),
        e1 = env("r1", "fake-a"),
        e2 = env("r2", "fake-b"),
        m1 = model("m1"),
        m2 = model("m2"),
        me1 = model("e1"),
        me2 = model("e2"),
        mx1 = model("x1"),
        extra = extra.replace("@DIR@", &q(&dir.0).replace('"', "")),
    );
    let d = DaemonProc::start_config(control, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    let w = World {
        record1: dir.0.join("r1.jsonl"),
        server1: servers[0].clone(),
        server2: servers[1].clone(),
        _dir: dir,
        d,
    };
    w.healthy().await;
    w
}

impl World {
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
            if s["daemon_state"] == "READY" && s["runtime"]["health"] == "healthy" {
                return;
            }
            assert!(Instant::now() < end, "never healthy: {s}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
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

    fn upstream(&self) -> u16 {
        let cfg = std::fs::read_to_string(self.d.config_path()).unwrap();
        cfg.split("[upstream]\nport = ")
            .nth(1)
            .and_then(|s| s.lines().next())
            .and_then(|s| s.parse().ok())
            .unwrap()
    }

    fn starts1(&self) -> usize {
        std::fs::read_to_string(&self.record1)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"kind\":\"argv\""))
            .count()
    }
}

fn out_json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Verifies: REQ-RT-006/AC1, REQ-CLI-001/AC1
///
/// `runtime list --json` shows each runtime's commit (from its git tree) and the SHA-256 of
/// its server binary; a commit that cannot be read is `null` with the reason, never a guess.
/// The text form shows the commit and the first hash characters.
#[tokio::test]
async fn runtime_list_json_has_commit_and_binary_hash() {
    let w = world("").await;
    let o = w.cli(&["runtime", "list", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = out_json(&o);
    let rows = v["runtimes"].as_array().expect("a runtimes array");
    assert_eq!(rows.len(), 2, "{v}");
    let row = |id: &str| {
        rows.iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("{id}: {v}"))
    };
    let (r1, r2) = (row("r1"), row("r2"));
    assert_eq!(r1["active"], true);
    assert_eq!(r2["active"], false);
    assert_eq!(r1["available"], true, "{r1}");
    assert_eq!(r1["fingerprint"]["commit"], COMMIT);
    assert_eq!(r1["fingerprint"]["binary_sha256"], sha256_hex(&w.server1));
    assert_eq!(r2["fingerprint"]["binary_sha256"], sha256_hex(&w.server2));
    assert_ne!(sha256_hex(&w.server1), sha256_hex(&w.server2));
    assert!(
        r2["fingerprint"]["commit"].is_null(),
        "no root: no commit: {r2}"
    );
    assert!(
        r2["fingerprint"]["commit_source"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "a null commit says why: {r2}"
    );
    assert_eq!(r1["capabilities"]["cpu_moe"]["present"], true);
    assert_eq!(r2["capabilities"]["cpu_moe"]["present"], false);
    let human = text(&w.cli(&["runtime", "list"]));
    assert!(human.contains(&sha256_hex(&w.server1)[..12]), "{human}");
    assert!(human.contains(&COMMIT[..12]), "{human}");
}

/// Verifies: REQ-PROF-003/AC2, REQ-PROF-005/AC1
///
/// `profile apply` says first what it will do (reload the model, or restart the runtime), then
/// applies, and the answer carries the oracle decision and the change that was made.
#[tokio::test]
async fn apply_states_reload_or_restart_first() {
    let w = world("").await;
    // the daemon started r1 with no profile: a profile of the same env is a model load
    let o = w.cli(&["profile", "apply", "M1", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}\n{}",
        text(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    let v = out_json(&o);
    assert_eq!(v["change"], "reload_model", "{v}");
    assert_eq!(v["profile"], "M1");
    assert_eq!(
        v["oracle"]["ok"], true,
        "the oracle decision is reported: {v}"
    );
    assert!(v["oracle"]["need_vram_gb"].is_number(), "{v}");
    assert_eq!(
        v["pid_before"], v["pid_after"],
        "a reload keeps the PID: {v}"
    );
    assert_eq!(w.starts1(), 1);

    let o = w.cli(&["profile", "apply", "E1"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}\n{}",
        text(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    let t = text(&o);
    let said = t
        .find("restarted")
        .unwrap_or_else(|| panic!("no restart statement:\n{t}"));
    let done = t
        .find("applied")
        .unwrap_or_else(|| panic!("no result line:\n{t}"));
    assert!(said < done, "the statement must come first:\n{t}");
    w.healthy().await;
    assert_eq!(
        w.starts1(),
        2,
        "a process-scope change started a new process"
    );

    let o = w.cli(&["profile", "apply", "E2"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}\n{}",
        text(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    let t = text(&o);
    let said = t
        .find("reloaded")
        .unwrap_or_else(|| panic!("no reload statement:\n{t}"));
    assert!(said < t.find("applied").unwrap(), "{t}");
    assert_eq!(w.starts1(), 2, "a model-scope change starts no process");
}

/// Verifies: REQ-RT-010/AC1 (Review Focus 5), REQ-CLI-001/AC1
///
/// `runtime use` of the active runtime exits 0 and starts nothing; a switch to the other runtime
/// and back works from the CLI and `runtime list` follows.
#[tokio::test]
async fn use_by_cli_is_a_no_op_for_the_active_runtime_and_switches_otherwise() {
    let w = world("").await;
    let o = w.cli(&["runtime", "use", "r1", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = out_json(&o);
    assert_eq!(v["change"], "none", "{v}");
    assert_eq!(v["pid_before"], v["pid_after"]);
    assert_eq!(w.starts1(), 1, "no restart");
    let o = w.cli(&["runtime", "use", "r2", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(out_json(&o)["change"], "restart_process");
    let list = out_json(&w.cli(&["runtime", "list", "--json"]));
    let active: Vec<&Value> = list["runtimes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["active"] == true)
        .collect();
    assert_eq!(active.len(), 1, "{list}");
    assert_eq!(active[0]["id"], "r2");
    let o = w.cli(&["runtime", "use", "nope", "--json"]);
    assert_eq!(o.status.code(), Some(5));
    assert_eq!(out_json(&o)["error"], "RUNTIME_NOT_FOUND");
}

/// A profile with the optimizations that a baseline turns off.
const Q_PROFILE: &str = "[profiles.Q]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\nctx_size = 4096\n\
                     host_register = true\nexpert_prefetch = true\n";

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC3
///
/// `profile derive-baseline Q --as Q_BASE` writes a new profile with every optimization off into
/// the config file (a backup first, the mode kept), the daemon reloads it, and deriving again
/// from the baseline gives the same profile.
#[tokio::test]
async fn derive_baseline_writes_profile() {
    let w = world(Q_PROFILE).await;
    let cfg = w.d.config_path();
    let before = std::fs::read(&cfg).unwrap();
    let mode = std::fs::metadata(&cfg).unwrap().permissions();
    let o = w.cli(&[
        "profile",
        "derive-baseline",
        "Q",
        "--as",
        "Q_BASE",
        "--json",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}\n{}",
        text(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    let v = out_json(&o);
    assert_eq!(v["derived"], "Q_BASE");
    let backup = PathBuf::from(v["backup"].as_str().expect("a backup path"));
    assert_eq!(
        std::fs::read(&backup).unwrap(),
        before,
        "the backup is the old file"
    );
    let after = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        after.starts_with(&String::from_utf8(before).unwrap()),
        "the old text is kept"
    );
    let doc: toml::Table = after.parse().unwrap();
    let base = &doc["profiles"]["Q_BASE"];
    assert_eq!(base["runtime"].as_str(), Some("r1"));
    assert_eq!(
        base["ctx_size"].as_integer(),
        Some(4096),
        "other settings are kept"
    );
    assert!(
        base.get("host_register").is_none(),
        "host registration is off: {base}"
    );
    assert!(
        base.get("expert_prefetch").is_none(),
        "expert prefetch is off: {base}"
    );
    assert!(
        doc["profiles"]["Q"].get("host_register").is_some(),
        "the source is untouched"
    );
    assert_eq!(
        std::fs::metadata(&cfg).unwrap().permissions(),
        mode,
        "the file mode is kept"
    );
    // the daemon reloaded it
    let shown = out_json(&w.cli(&["profile", "show", "Q_BASE", "--json"]));
    assert_eq!(shown["id"], "Q_BASE", "{shown}");
    // idempotent: a baseline of the baseline is the same profile
    let o = w.cli(&[
        "profile",
        "derive-baseline",
        "Q_BASE",
        "--as",
        "Q_BASE2",
        "--json",
    ]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let doc: toml::Table = std::fs::read_to_string(&cfg).unwrap().parse().unwrap();
    assert_eq!(
        doc["profiles"]["Q_BASE"]["ctx_size"],
        doc["profiles"]["Q_BASE2"]["ctx_size"]
    );
    let strip = |t: &toml::Value| {
        let mut t = t.clone();
        t.as_table_mut().unwrap().remove("description");
        t
    };
    assert_eq!(
        strip(&doc["profiles"]["Q_BASE"]),
        strip(&doc["profiles"]["Q_BASE2"])
    );
}

/// A chat reply of `n` pieces, one each `delay_ms`.
fn slow_chat(n: usize, delay_ms: u64) -> String {
    let items = vec!["\"x\""; n].join(", ");
    format!(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = [{items}]\n\
         delay_ms = {delay_ms}\n"
    )
}

/// Start a streaming chat for `M1` through the proxy and read its first piece. The rest of the
/// body is read by the returned task, which gives (the text, whether the body ended in error).
async fn start_stream(w: &World) -> tokio::task::JoinHandle<(String, bool)> {
    let body = serde_json::json!({
        "model": "M1", "stream": true, "messages": [{"role": "user", "content": "hi"}]
    });
    let mut resp = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", w.d.log());
    let first = resp.chunk().await.unwrap().expect("a first piece");
    let mut text = String::from_utf8_lossy(&first).into_owned();
    tokio::spawn(async move {
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => text.push_str(&String::from_utf8_lossy(&c)),
                Ok(None) => return (text, false),
                Err(_) => return (text, true),
            }
        }
    })
}

impl World {
    async fn counts(&self) -> Value {
        let v = reqwest::get(self.d.url("/admin/requests")).await;
        match v {
            Ok(r) if r.status() == 200 => r.json().await.unwrap(),
            _ => {
                let token =
                    std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token"))
                        .unwrap();
                reqwest::Client::new()
                    .get(self.d.url("/admin/requests"))
                    .bearer_auth(token.trim())
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap()
            }
        }
    }

    async fn emergency_stop(&self) {
        let token =
            std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
        let r = reqwest::Client::new()
            .post(self.d.url("/admin/runtime/emergency-stop"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    /// The CLI as a child process, so the test can read what it prints while it waits.
    fn cli_spawn(&self, args: &[&str]) -> std::process::Child {
        let cfg = self.d.config_path();
        std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
            .args(["--config", cfg.to_str().unwrap()])
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", self.d.runtime_dir())
            .env_remove("XDG_CONFIG_HOME")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// Wait, with a limit, for a CLI child to end; past it, that child is killed.
    async fn cli_ends(&self, cli: &mut std::process::Child) {
        let deadline = Instant::now() + Duration::from_secs(90);
        while cli.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                cli.kill().unwrap();
                cli.wait().unwrap();
                let mut said = String::new();
                if let Some(mut err) = cli.stderr.take() {
                    err.read_to_string(&mut said).unwrap();
                }
                panic!("the CLI never ended\nits stderr: {said}\n{}", self.d.log());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait for the daemon to log that the switch itself (not its dry run) has started.
    async fn switch_started(&self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.d.log().contains(">>> SWITCH:") {
            assert!(Instant::now() < deadline, "{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The CLI on a thread of its own, so the test can watch the daemon while it waits.
    fn cli_bg(&self, args: &[&str]) -> tokio::task::JoinHandle<Output> {
        let cfg = self.d.config_path();
        let mut full = vec!["--config".to_string(), cfg.to_str().unwrap().to_string()];
        full.extend(args.iter().map(|a| (*a).to_owned()));
        let (home, rt) = (self.d.home.0.clone(), self.d.runtime_dir().to_path_buf());
        tokio::task::spawn_blocking(move || {
            assert_cmd::Command::cargo_bin("lazyllama")
                .unwrap()
                .args(full)
                .env("HOME", home)
                .env("XDG_RUNTIME_DIR", rt)
                .env_remove("XDG_CONFIG_HOME")
                .timeout(Duration::from_secs(90))
                .output()
                .unwrap()
        })
    }
}

/// Verifies: REQ-RT-010/AC1
///
/// Through the daemon: a chat stream that the proxy forwards is counted, `runtime use` waits for
/// it to end, and the stream arrives whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_cli_switch_waits_for_a_proxy_stream() {
    let gate = Gate::new();
    let w = world_full(&gate.scenario(), "", &slow_chat(8, 600)).await;
    let stream = start_stream(&w).await;
    assert_eq!(w.counts().await["active"], 1);
    let mut cli = w.cli_spawn(&["runtime", "use", "r2"]);
    // the CLI reads the count before it prints: only after that may the stream end
    let (mut t, mut rest) = first_line(cli.stdout.take().unwrap()).await;
    w.switch_started().await;
    // the time in which a switch that does not wait would finish
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        cli.try_wait().unwrap().is_none(),
        "the switch did not wait for the stream"
    );
    gate.release();
    let (body, broken) = stream.await.unwrap();
    assert!(!broken, "the stream was cut: {body}");
    assert!(body.contains("[DONE]"), "{body}");
    assert_eq!(body.matches("\"content\":\"x\"").count(), 8, "{body}");
    w.cli_ends(&mut cli).await;
    rest.read_to_string(&mut t).unwrap();
    let o = cli.wait_with_output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(t.contains("1 active"), "the count is stated: {t}");
    assert!(
        t.find("restarted").unwrap() < t.find("applied").unwrap(),
        "{t}"
    );
    assert_eq!(w.counts().await["active"], 0);
}

/// Verifies: REQ-RT-010/AC1
///
/// `runtime use --force` cancels the proxy stream: the client gets a broken body, never a
/// `[DONE]` that would claim a complete answer, and the switch does not wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_forced_cli_switch_cuts_the_proxy_stream() {
    let w = world_with("", &slow_chat(100, 500)).await;
    let stream = start_stream(&w).await;
    let began = Instant::now();
    let o = w.cli(&["runtime", "use", "r2", "--force", "--json"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "it waited for the stream"
    );
    assert_eq!(out_json(&o)["cancelled"], 1);
    let (body, broken) = stream.await.unwrap();
    assert!(broken, "a cancelled stream must not end cleanly: {body}");
    assert!(!body.contains("[DONE]"), "{body}");
    assert_eq!(w.counts().await["active"], 0);
}

/// Verifies: REQ-RT-010/AC1, REQ-PROF-003/AC1
///
/// Two changes wait behind the same stream. The second was planned as a model reload of the
/// runtime that the first replaces: once it gets its turn it must restart the right runtime,
/// not load its model into the other one.
#[tokio::test]
async fn a_change_planned_before_another_switch_is_planned_again() {
    let r = rig();
    r.apply("M1").await;
    let stream = r.inst.in_flight().enter();
    let to_r2 = prepare_runtime(&r.inst, "r2").await.unwrap();
    let to_m2 = prepare_profile(&r.inst, "M2").await.unwrap();
    assert_eq!(to_m2.change, Change::ReloadModel);
    let inst = r.inst.clone();
    let first = tokio::spawn(async move { execute(&inst, &to_r2, false).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let inst = r.inst.clone();
    let second = tokio::spawn(async move { execute(&inst, &to_m2, false).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(stream);
    first.await.unwrap().unwrap();
    let rep = second.await.unwrap().unwrap();
    r.up().await;
    assert_eq!(rep.change, Change::RestartProcess, "the plan was stale");
    let unit = r.inst.current_unit().await.unwrap();
    assert_eq!(
        (unit.runtime.as_str(), unit.profile.as_deref()),
        ("r1", Some("M2"))
    );
    assert_eq!(r.starts("r1"), 2);
    assert!(
        r.requests("r2", "/models/load").is_empty(),
        "M2 went to the wrong runtime"
    );
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// `force` works while another switch already waits for the streams: it cancels them, and
/// both changes go on, in order.
#[tokio::test]
async fn force_is_not_stuck_behind_a_waiting_switch() {
    let r = rig();
    r.apply("M1").await;
    let guard = r.inst.in_flight().enter();
    let signal = guard.cancel_signal();
    let stream = tokio::spawn(async move {
        signal.await;
        drop(guard);
    });
    let to_r2 = prepare_runtime(&r.inst, "r2").await.unwrap();
    let back = prepare_profile(&r.inst, "M2").await.unwrap();
    let inst = r.inst.clone();
    let waiting = tokio::spawn(async move { execute(&inst, &to_r2, false).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let forced = tokio::time::timeout(Duration::from_secs(30), execute(&r.inst, &back, true))
        .await
        .expect("the forced change is stuck behind the waiting one")
        .unwrap();
    assert_eq!(forced.cancelled, 1);
    waiting.await.unwrap().unwrap();
    stream.await.unwrap();
    r.up().await;
    assert_eq!(r.inst.current_unit().await.unwrap().runtime, "r1");
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// Ctrl-C on a waiting `runtime use` (the CLI process ends, the connection closes) gives the
/// switch up: nothing changes when the stream ends later.
#[tokio::test(flavor = "multi_thread")]
async fn a_killed_cli_gives_up_the_waiting_switch() {
    let gate = Gate::new();
    let w = world_full(&gate.scenario(), "", &slow_chat(8, 600)).await;
    let stream = start_stream(&w).await;
    let mut cli = w.cli_spawn(&["runtime", "use", "r2"]);
    let (_first, _rest) = first_line(cli.stdout.take().unwrap()).await;
    w.switch_started().await;
    // the time in which a switch that does not wait would finish
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(cli.try_wait().unwrap().is_none(), "the CLI did not wait");
    cli.kill().unwrap();
    cli.wait().unwrap();
    // the daemon logs nothing when it gives a switch up: the stream stays held while it
    // notices the closed connection
    tokio::time::sleep(Duration::from_millis(3000)).await;
    gate.release();
    let (_, broken) = stream.await.unwrap();
    assert!(!broken);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let list = out_json(&w.cli(&["runtime", "list", "--json"]));
    assert_eq!(list["active"], "r1", "{list}");
    assert_eq!(w.starts1(), 1);
}

/// Verifies: REQ-PROF-006/AC1
///
/// A name that exists (ignoring case), a bad ID and an unknown source are refused with the
/// config file untouched.
#[tokio::test]
async fn derive_baseline_refusals_write_nothing() {
    let w = world(Q_PROFILE).await;
    let cfg = w.d.config_path();
    let o = w.cli(&[
        "profile",
        "derive-baseline",
        "Q",
        "--as",
        "Q_BASE",
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    // refusals leave the file alone
    let snapshot = std::fs::read(&cfg).unwrap();
    for (src, new) in [("Q", "q_base"), ("Q", "Q"), ("Q", "bad id!"), ("NOPE", "Z")] {
        let o = w.cli(&["profile", "derive-baseline", src, "--as", new, "--json"]);
        assert_ne!(o.status.code(), Some(0), "{src} -> {new}: {}", text(&o));
        assert!(out_json(&o)["error"].is_string(), "{src} -> {new}");
        assert_eq!(
            std::fs::read(&cfg).unwrap(),
            snapshot,
            "{src} -> {new} wrote the file"
        );
    }
    let o = w.cli(&[
        "profile",
        "derive-baseline",
        "Q",
        "--as",
        "q_base",
        "--json",
    ]);
    assert_eq!(
        o.status.code(),
        Some(5),
        "an existing id ignoring case is refused"
    );
}

// ───────────────────────────── fix round 1: the real router ─────────────────────────────

/// The `preset` text the router lists for `id`, and its state.
async fn listed(r: &Rig, id: &str) -> (String, String) {
    let listing: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/models", r.port))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let m = listing["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("{id} not listed: {listing}"));
    (
        m["status"]["preset"].as_str().unwrap_or_default().into(),
        m["status"]["value"].as_str().unwrap_or_default().into(),
    )
}

fn set_ctx(r: &Rig, profile: &str, ctx: i64) {
    r.mutate(|c| {
        c.profiles
            .get_mut(profile)
            .unwrap()
            .params
            .insert("ctx_size".into(), toml::Value::Integer(ctx));
    });
}

/// Verifies: REQ-PROF-003/AC1, REQ-PROF-005/AC1
///
/// The router reads its preset again only when asked: after an apply the router itself lists
/// the new value for the model, and the model is ready.
#[tokio::test]
async fn reload_applies_new_preset_values() {
    let r = rig();
    r.apply("M1").await;
    set_ctx(&r, "M1", 8192);
    r.apply("M1").await;
    let (preset, state) = listed(&r, "M1").await;
    assert!(preset.contains("ctx-size = 8192"), "stale preset: {preset}");
    assert_eq!(state, "loaded");
    let asked = r
        .records("r1")
        .iter()
        .any(|e| e["kind"] == "request" && e["query"] == "reload=1");
    assert!(asked, "the router was never asked to read the preset again");
    r.stop().await;
}

/// Verifies: REQ-PROF-010/AC1 (INV-02: the effect of `?reload=1` is checked, not assumed)
///
/// A router that does not read the preset again makes the apply fail with the way out named;
/// nothing is recorded as applied and no process is restarted behind the operator's back.
#[tokio::test]
async fn a_router_that_ignores_reload_is_an_error() {
    let w = world_full("ignore_reload = true\n", "", "").await;
    assert_eq!(
        w.cli(&["profile", "apply", "M1", "--json"]).status.code(),
        Some(0)
    );
    let cfg = w.d.config_path();
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, text.replacen("ctx_size = 4096", "ctx_size = 8192", 1)).unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
    let o = w.cli(&["profile", "apply", "M1", "--json"]);
    assert_eq!(o.status.code(), Some(5), "{}", self::text(&o));
    let msg = out_json(&o)["message"].as_str().unwrap().to_string();
    assert!(
        msg.contains("service restart") && msg.contains("preset"),
        "{msg}"
    );
    assert_eq!(w.starts1(), 1, "no silent restart");
}

/// Verifies: REQ-RT-010/AC1 (DEC-03), REQ-PROF-005/AC1
///
/// The apply is not done until the router lists the model READY, and the ensure lock stays held
/// meanwhile. A stop during the load ends it with an error.
#[tokio::test(flavor = "multi_thread")]
async fn apply_waits_until_the_model_is_ready() {
    let h = "[profiles.H]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\nctx_size = 512\n\
             est_vram_gb = 0.1\nest_ram_gb = 0.1\n";
    let w = world_full("", h, "[[models]]\nid = \"H\"\nnever_loads = true\n").await;
    let cli = w.cli_bg(&["profile", "apply", "H", "--json"]);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        !cli.is_finished(),
        "reported done while the model still loads"
    );
    let o = w.cli(&["service", "stop", "--yes"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    let o = cli.await.unwrap();
    assert_eq!(o.status.code(), Some(5), "{}", text(&o));
    assert!(out_json(&o)["message"].as_str().unwrap().contains("stop"));
}

/// The runtime dies while a switch polls it for a model: the poll, which carries the key, ends
/// with the runtime and not with the load budget.
#[tokio::test]
async fn a_model_load_poll_ends_when_the_runtime_dies() {
    let r = rig();
    let never = MODELS.replace("id = \"M2\"\n", "id = \"M2\"\nnever_loads = true\n");
    std::fs::write(r.dir.0.join("scenario.toml"), never).unwrap();
    r.apply("M1").await;
    let p = prepare_profile(&r.inst, "M2").await.unwrap();
    let before = r.requests("r1", "/models/load").len();
    let inst = r.inst.clone();
    let switch = tokio::spawn(async move { execute(&inst, &p, false).await });
    wait_for("the load of M2 is asked for", || {
        r.requests("r1", "/models/load").len() > before
    })
    .await;
    kill_runtime(&r);
    let done = tokio::time::timeout(Duration::from_secs(10), switch)
        .await
        .expect("the switch still polls a runtime that is gone")
        .unwrap();
    assert!(done.is_err(), "{done:?}");
    r.stop().await;
}

/// Verifies: REQ-PROF-003/AC1
///
/// The runtime is restarted and not yet healthy: a model change and the tuner's question whether
/// a model is held wait for it.
#[tokio::test]
async fn a_model_change_while_the_runtime_starts_waits_for_it() {
    let r = rig();
    r.mutate(|c| {
        let env = &mut c.runtimes.get_mut("r1").unwrap().env;
        env.insert("FAKE_START_DELAY_MS".into(), "1500".into());
    });
    r.apply("M1").await;
    let unit = r.inst.current_unit().await.unwrap();
    r.inst.restart_main(unit.clone()).await.unwrap();
    assert_eq!(*r.inst.ready_rx().borrow(), UpstreamState::Starting);
    let held = r.inst.holds("M1").await;
    assert_eq!(held, Ok(false), "asked while the runtime starts");
    r.inst.restart_main(unit).await.unwrap();
    let p = prepare_profile(&r.inst, "M2").await.unwrap();
    assert_eq!(p.change, Change::ReloadModel);
    let done = execute(&r.inst, &p, false).await;
    assert!(done.is_ok(), "{done:?}");
    r.stop().await;
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// SIGKILL the rig's own runtime process (not its guard), by exact PID.
fn kill_runtime(r: &Rig) {
    let marker = r.dir.0.join("state").display().to_string();
    let runtime = live_with_marker(&marker)
        .into_iter()
        .find(|p| !cmdline(p.pid).contains("runtime-guard"))
        .expect("the runtime runs");
    let pid = rustix::process::Pid::from_raw(runtime.pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
}

/// Verifies: REQ-RT-010/AC1
///
/// A load that the router reports as failed is an error, not an applied profile.
#[tokio::test]
async fn a_failed_load_is_an_error() {
    let h = "[profiles.F]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\nctx_size = 512\n\
             est_vram_gb = 0.1\nest_ram_gb = 0.1\n";
    let w = world_full("fail_loads = [\"F\"]\n", h, "[[models]]\nid = \"F\"\n").await;
    let o = w.cli(&["profile", "apply", "F", "--json"]);
    assert_eq!(o.status.code(), Some(5), "{}", text(&o));
    assert!(out_json(&o)["message"].as_str().unwrap().contains("fail"));
}

/// Verifies: REQ-PROF-003/AC1
///
/// Another model became resident without an apply (a proxy request): applying the first profile
/// again is a reload, not a false "nothing changes".
#[tokio::test]
async fn apply_after_another_model_was_loaded_is_not_a_no_op() {
    let w = world_full("max_loaded = 1\n", "", "").await;
    assert_eq!(
        w.cli(&["profile", "apply", "M1", "--json"]).status.code(),
        Some(0)
    );
    let body = serde_json::json!({"model": "M2", "messages": [{"role": "user", "content": "x"}]});
    let resp = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{}", w.d.log());
    let o = w.cli(&["profile", "apply", "M1", "--json"]);
    assert_eq!(out_json(&o)["change"], "reload_model", "{}", text(&o));
}

/// Verifies: REQ-RT-010/AC1
///
/// Ctrl+K or `service stop` cancels a switch that waits: it reports so and starts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_cancels_a_waiting_switch() {
    for stop in [["service", "stop", "--yes"].as_slice(), &["emergency"]] {
        let w = world_with("", &slow_chat(100, 500)).await;
        let stream = start_stream(&w).await;
        let cli = w.cli_bg(&["runtime", "use", "r2", "--json"]);
        // the daemon logs this when the switch itself (not its dry run) starts waiting
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !w.d.log().contains(">>> SWITCH:") {
            assert!(std::time::Instant::now() < deadline, "{}", w.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!cli.is_finished());
        if stop == ["emergency"].as_slice() {
            w.emergency_stop().await;
        } else {
            assert_eq!(w.cli(stop).status.code(), Some(0));
        }
        let o = tokio::time::timeout(Duration::from_secs(20), cli)
            .await
            .expect("the switch still waits after the stop")
            .unwrap();
        assert_eq!(
            o.status.code(),
            Some(5),
            "{stop:?}: {}\n{}",
            text(&o),
            w.d.log()
        );
        assert!(out_json(&o)["message"].as_str().unwrap().contains("stop"));
        let _ = stream.await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let list = out_json(&w.cli(&["runtime", "list", "--json"]));
        assert!(list["active"].is_null(), "something started again: {list}");
        assert_eq!(w.starts1(), 1);
    }
}

/// Verifies: REQ-PROF-005/AC1
///
/// The config changes while a switch waits, so the target is no longer valid: refused before
/// anything stops.
#[tokio::test]
async fn a_target_that_became_invalid_during_the_wait_is_refused() {
    let r = rig();
    r.apply("M1").await;
    let pid1 = r.inst.main_pid().await.unwrap();
    let stream = r.inst.in_flight().enter();
    let p = prepare_runtime(&r.inst, "r2").await.unwrap();
    let inst = r.inst.clone();
    let task = tokio::spawn(async move { execute(&inst, &p, false).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.mutate(|c| {
        c.profiles
            .get_mut("X1")
            .unwrap()
            .params
            .insert("n_cpu_moe".into(), toml::Value::Integer(3));
    });
    drop(stream);
    let e = task.await.unwrap().unwrap_err();
    assert!(matches!(e, SwitchError::Capability(_)), "{e}");
    assert_eq!(
        r.inst.main_pid().await,
        Some(pid1),
        "the old process was stopped"
    );
    assert!(alive(pid1));
    r.stop().await;
}

/// Verifies: REQ-PROF-011/AC1
///
/// Apply, change `process_env`, reload, look (`runtime list`), restart: the runtime starts again
/// with the current env.
#[tokio::test]
async fn service_restart_after_a_reload_starts_with_the_current_config() {
    let w = world("").await;
    assert_eq!(
        w.cli(&["profile", "apply", "E1", "--json"]).status.code(),
        Some(0)
    );
    w.healthy().await;
    let cfg = w.d.config_path();
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(
        &cfg,
        text.replace("GGML_PROFILE_MARK = \"e\"", "GGML_PROFILE_MARK = \"f\""),
    )
    .unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
    assert_eq!(w.cli(&["runtime", "list"]).status.code(), Some(0));
    let o = w.cli(&["service", "restart"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}\n{}",
        self::text(&o),
        w.d.log()
    );
    w.healthy().await;
    let record = std::fs::read_to_string(&w.record1).unwrap();
    let env = record
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .rfind(|e| e["kind"] == "env")
        .unwrap();
    assert_eq!(env["env"]["GGML_PROFILE_MARK"], "f");
}

/// Verifies: REQ-RT-010/AC1
///
/// A client that stopped reading does not keep a forced switch waiting: the slot and the
/// upstream are released without the client's help.
#[tokio::test(flavor = "multi_thread")]
async fn force_releases_a_client_that_never_reads() {
    use tokio::io::AsyncWriteExt;
    let piece = "y".repeat(256 * 1024);
    let items = vec![format!("\"{piece}\""); 64].join(", ");
    let route = format!(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"chunks\"\nitems = [{items}]\ndelay_ms = 0\n"
    );
    let w = world_with("", &route).await;
    let body = r#"{"model":"M1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", w.d.control_port))
        .await
        .unwrap();
    let req = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(w.counts().await["active"], 1);
    let cli = w.cli_bg(&["runtime", "use", "r2", "--force", "--json"]);
    let o = tokio::time::timeout(Duration::from_secs(30), cli)
        .await
        .expect("the forced switch hangs on a client that does not read")
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(w.counts().await["active"], 0);
    drop(sock);
}

/// Verifies: REQ-CLI-001/AC1 (design §15: a refusal exits 5)
#[tokio::test]
async fn every_refusal_exits_5() {
    let w = world("").await;
    for args in [
        ["profile", "apply", "NOPE", "--json"].as_slice(),
        &["profile", "show", "NOPE", "--json"],
        &["profile", "derive-baseline", "NOPE", "--as", "Z", "--json"],
        &["runtime", "use", "nope", "--json"],
    ] {
        let o = w.cli(args);
        assert_eq!(o.status.code(), Some(5), "{args:?}: {}", text(&o));
        let v = out_json(&o);
        assert!(v["error"].is_string() && v["message"].is_string(), "{v}");
        assert_ne!(v["error"], "ERROR", "the daemon's code is kept: {v}");
    }
}

/// Verifies: REQ-PROF-003/AC2
///
/// With `--json` the statement goes to stderr before the change; stdout stays one JSON object.
#[tokio::test]
async fn json_apply_states_the_change_on_stderr() {
    let w = world("").await;
    let o = w.cli(&["profile", "apply", "E1", "--json"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(out_json(&o)["change"], "restart_process");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("restarted"), "no statement on stderr: {err}");
}

/// Verifies: REQ-PROF-005/AC1
///
/// The oracle says it does not fit: the decision is reported and nothing is stopped or loaded.
#[tokio::test]
async fn apply_that_does_not_fit_is_refused_by_the_oracle() {
    let big = "[profiles.BIG]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\n\
               est_vram_gb = 100000.0\nest_ram_gb = 0.1\n\
               process_env = { GGML_PROFILE_MARK = \"big\" }\n";
    let w = world(big).await;
    let o = w.cli(&["profile", "apply", "BIG", "--json"]);
    assert_eq!(o.status.code(), Some(5), "{}", text(&o));
    let v = out_json(&o);
    assert_eq!(v["error"], "ORACLE_REJECTED", "{v}");
    assert!(
        v["message"].as_str().unwrap().contains("100000.0 GB VRAM"),
        "{v}"
    );
    assert_eq!(w.starts1(), 1);
    assert!(
        !std::fs::read_to_string(&w.record1)
            .unwrap()
            .contains("/models/load"),
        "something was loaded"
    );
}

/// Verifies: REQ-PROF-006/AC1
///
/// Concurrent derives lose no profile.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_derives_keep_every_profile() {
    let w = world(Q_PROFILE).await;
    let tasks: Vec<_> = (0..8)
        .map(|n| {
            let name = format!("Q{n}");
            w.cli_bg(&["profile", "derive-baseline", "Q", "--as", &name, "--json"])
        })
        .collect();
    for t in tasks {
        let o = t.await.unwrap();
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
    }
    let doc: toml::Table = std::fs::read_to_string(w.d.config_path())
        .unwrap()
        .parse()
        .unwrap();
    for n in 0..8 {
        assert!(
            doc["profiles"].get(format!("Q{n}")).is_some(),
            "Q{n} is lost"
        );
    }
}

/// Verifies: REQ-SEC-013/AC1, REQ-RT-010/AC1
///
/// With the operator's `router_ini` in charge, `profile apply` is refused before any change and
/// says what to do; `runtime use` still works and records nothing as applied.
#[tokio::test]
async fn apply_is_refused_while_router_ini_is_in_charge() {
    let dir = ShortDir::new("ri");
    let model = gguf(&dir.0.join("m.gguf"));
    let ini = dir.0.join("router.ini");
    std::fs::write(
        &ini,
        format!("[M1]\nmodel = {}\nctx-size = 512\n", model.display()),
    )
    .unwrap();
    let bin = dir.0.join("llama-server");
    std::fs::copy(fake_bin(), &bin).unwrap();
    // v1 has no runtime env table: the fake reads its help from a file beside the binary
    std::fs::copy(
        fixture("fake-a/help.txt"),
        dir.0.join("llama-server.help.txt"),
    )
    .unwrap();
    let (control, upstream) = (free_port(), free_port());
    let cfg = format!(
        "control_port = {control}\nport = {upstream}\nllama_server = {}\nrouter_ini = {}\n\
         runtime_process_mode = \"managed\"\n",
        q(&bin),
        q(&ini),
    );
    let d = DaemonProc::start_config(control, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    let w = World {
        record1: dir.0.join("none.jsonl"),
        server1: bin.clone(),
        server2: bin,
        _dir: dir,
        d,
    };
    w.healthy().await;
    let o = w.cli(&["profile", "apply", "M1", "--json"]);
    assert_eq!(o.status.code(), Some(5), "{}\n{}", text(&o), w.d.log());
    let msg = out_json(&o)["message"].as_str().unwrap().to_string();
    assert!(
        msg.contains("router_ini") && msg.contains("migrate"),
        "{msg}"
    );
}

/// Verifies: REQ-RT-006/AC1
///
/// A rebuilt `libllama` or changed `capability_overrides` are seen without a restart.
#[tokio::test]
async fn facts_follow_the_libraries_and_the_overrides() {
    let r = rig();
    let dir = r.dir.0.join("build");
    std::fs::create_dir_all(&dir).unwrap();
    let server = dir.join("llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    std::fs::write(dir.join("libllama.so"), b"one").unwrap();
    r.mutate(|c| c.runtimes.get_mut("r2").unwrap().server = server.clone());
    let a = r.inst.runtime_facts("r2").await.unwrap();
    std::fs::write(dir.join("libllama.so"), b"three").unwrap();
    let b = r.inst.runtime_facts("r2").await.unwrap();
    assert_ne!(
        a.fingerprint.libs.value, b.fingerprint.libs.value,
        "stale libs"
    );
    assert!(!b.caps.has("cpu_moe"));
    r.mutate(|c| {
        c.runtimes
            .get_mut("r2")
            .unwrap()
            .capability_overrides
            .insert("cpu_moe".into(), true);
    });
    let c = r.inst.runtime_facts("r2").await.unwrap();
    assert!(c.caps.has("cpu_moe"), "stale capabilities");
}

// ───────────────────────────── fix round 2: the router's spellings ─────────────────────────

/// A runtime `r3` with the committed help of a real build and the given preset globals, and the
/// profile `G1` on it. `top` goes before the scenario's first table.
fn rig_upstream(globals: &str, profile: &str, top: &str) -> Rig {
    let help = q(&fixture("upstream/8cef8201a/help.txt"));
    let version = q(&fixture("upstream/8cef8201a/version.txt"));
    let dir_token = ShortDir::new("up");
    let record = dir_token.0.join("r3.jsonl");
    std::fs::write(&record, "").unwrap();
    let scenario = dir_token.0.join("r3.toml");
    let g1 = "\n[[models]]\nid = \"G1\"\n";
    std::fs::write(&scenario, format!("{top}{MODELS}{g1}")).unwrap();
    let extra = format!(
        "[runtimes.r3]\ntype = \"llama.cpp\"\nserver = {s}\n\
         env = {{ FAKE_SCENARIO = {sc}, FAKE_RECORD = {rec}, FAKE_HELP_FIXTURE = {help}, \
         FAKE_VERSION_FIXTURE = {version} }}\n\
         preset_globals = {{ {globals} }}\n\n\
         [profiles.G1]\nruntime = \"r3\"\nmodel = \"/m/g1.gguf\"\nctx_size = 4096\n{profile}\n",
        s = q(fake_bin()),
        sc = q(&scenario),
        rec = q(&record),
    );
    let mut r = rig_with(&extra);
    r.records3 = Some(dir_token);
    r
}

impl Rig {
    fn reloads(&self) -> usize {
        let file = self.records3.as_ref().unwrap().0.join("r3.jsonl");
        std::fs::read_to_string(file)
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"reload=1\""))
            .count()
    }
}

/// Apply `G1`, change its context and apply again: a model reload through the router.
async fn reload_g1(r: &Rig) -> Result<SwitchReport, SwitchError> {
    r.apply("G1").await;
    set_ctx(r, "G1", 8192);
    let p = prepare_profile(&r.inst, "G1").await.unwrap();
    assert_eq!(p.change, Change::ReloadModel);
    execute(&r.inst, &p, false).await
}

async fn reload_confirms(globals: &str, profile: &str, listed_line: &str) {
    let r = rig_upstream(globals, profile, "");
    reload_g1(&r).await.expect("the reload was not confirmed");
    let (preset, state) = listed(&r, "G1").await;
    assert!(preset.contains(listed_line), "{preset}");
    assert!(preset.contains("ctx-size = 8192"), "{preset}");
    assert_eq!(state, "loaded");
    r.stop().await;
}

/// Verifies: REQ-PROF-003/AC1 (INV-02: the spellings come from the runtime's help)
///
/// `config migrate` keeps `ngl`; the router lists `n-gpu-layers`.
#[tokio::test]
async fn reload_confirms_short_keys_of_preset_globals() {
    reload_confirms("ngl = \"99\"", "", "n-gpu-layers = 99").await;
}

/// Verifies: REQ-PROF-003/AC1
#[tokio::test]
async fn a_long_model_key_wins_over_a_short_global_key() {
    let own = "ngl = 50";
    reload_confirms("ngl = \"99\"", own, "n-gpu-layers = 50").await;
}

/// Verifies: REQ-PROF-003/AC1
#[tokio::test]
async fn reload_confirms_an_env_name_key() {
    reload_confirms("LLAMA_ARG_CACHE_REUSE = \"256\"", "", "cache-reuse = 256").await;
}

/// Verifies: REQ-PROF-003/AC1
#[tokio::test]
async fn reload_confirms_a_negated_boolean() {
    reload_confirms("no-mmap = \"true\", nkvo = \"1\"", "", "mmap = false").await;
}

/// Verifies: REQ-PROF-003/AC1
///
/// The router leaves tags and alias out of its listing.
#[tokio::test]
async fn reload_does_not_require_the_keys_the_router_strips() {
    reload_confirms("tags = \"a,b\", alias = \"other\"", "", "ctx-size").await;
}

/// Verifies: REQ-PROF-003/AC1, REQ-PROF-010/AC1
///
/// The router's own command line wins over the preset: the error shows key, shown and expected
/// value, and the router is given the old preset again.
#[tokio::test]
async fn a_refused_preset_is_taken_back_out_of_the_router() {
    let r = rig_upstream("", "", "listing_override = { ctx-size = \"4096\" }\n");
    let e = reload_g1(&r).await.unwrap_err().to_string();
    assert!(e.contains("ctx-size = 4096, not 8192"), "{e}");
    assert!(e.contains("old preset is back"), "{e}");
    assert!(e.contains("unloaded"), "{e}");
    assert_eq!(r.reloads(), 2, "{e}");
    r.stop().await;
}

/// Verifies: REQ-PROF-003/AC1 (INV-18: an unknown state is not reported as applied)
///
/// The old preset cannot be confirmed either: nothing counts as applied, so the next apply does a
/// real reload even when the model is READY and the config is back to what was applied.
#[tokio::test]
async fn an_unknown_router_state_forgets_what_was_applied() {
    let r = rig_upstream("", "", "listing_override = { ctx-size = \"1\" }\n");
    let e = reload_g1(&r).await.unwrap_err().to_string();
    assert!(e.contains("may still hold the new preset"), "{e}");
    assert_eq!(listed(&r, "G1").await.1, "loaded");
    set_ctx(&r, "G1", 4096);
    let p = prepare_profile(&r.inst, "G1").await.unwrap();
    assert_eq!(p.change, Change::ReloadModel);
    r.stop().await;
}

/// A backend whose stop takes a while, and says when it began.
struct SlowStop(Arc<dyn Backend>, Arc<std::sync::atomic::AtomicBool>);

impl Backend for SlowStop {
    fn id(&self) -> &str {
        self.0.id()
    }
    fn executable(&self) -> &Path {
        self.0.executable()
    }
    fn capabilities<'a>(
        &'a self,
        env: &'a EffectiveEnv,
        def: Option<&'a RuntimeDef>,
    ) -> BoxFuture<'a, Result<CapabilitySet, CapabilityProbeError>> {
        self.0.capabilities(env, def)
    }
    fn fingerprint<'a>(
        &'a self,
        def: &'a RuntimeDef,
        caps: &'a CapabilitySet,
    ) -> BoxFuture<'a, Fingerprint> {
        self.0.fingerprint(def, caps)
    }
    fn validate_profile(
        &self,
        p: &Profile,
        def: Option<&RuntimeDef>,
        caps: &CapabilitySet,
        mode: ServeMode,
    ) -> Result<ResolvedArgs, CapabilityError> {
        self.0.validate_profile(p, def, caps, mode)
    }
    fn start<'a>(&'a self, spec: &'a LaunchSpec) -> BoxFuture<'a, Result<Running, StartError>> {
        self.0.start(spec)
    }
    fn stop<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Result<(), StopError>> {
        Box::pin(async move {
            self.1.store(true, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(800)).await;
            self.0.stop(r).await
        })
    }
    fn health<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Health> {
        self.0.health(r)
    }
}

/// Verifies: REQ-PROF-005/AC1
///
/// A reload that changes the env while the old process drains cannot leave nothing running.
#[tokio::test]
async fn a_config_reload_during_the_drain_does_not_refuse_the_new_process() {
    let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stopping.clone();
    let r = rig_wrapped("", move |b| Arc::new(SlowStop(b, flag.clone())));
    r.apply("M1").await;
    let p = prepare_profile(&r.inst, "E1").await.unwrap();
    let inst = r.inst.clone();
    let task = tokio::spawn(async move { execute(&inst, &p, false).await });
    while !stopping.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    r.mutate(|c| {
        c.profiles
            .get_mut("E1")
            .unwrap()
            .process_env
            .insert("GGML_PROFILE_MARK".into(), "f".into());
    });
    let report = task.await.unwrap().expect("the new process was refused");
    assert!(alive(report.pid_after.unwrap()));
    r.stop().await;
}

// ------------------------------------------------ `runtime use` of the active runtime (T4.10)

/// `runtime use r1` after `change`: it restarts into the new config, and then holds it.
async fn use_after(r: &Rig, change: impl FnOnce(&mut ConfigV2)) {
    let before = r.inst.main_pid().await;
    r.mutate(change);
    let p = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(p.change, Change::RestartProcess);
    let rep = r.run(&p, false).await;
    assert_eq!(rep.pid_before, before);
    assert_ne!(rep.pid_after, before, "a new process");
    let again = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(
        again.change,
        Change::None,
        "the new process holds the config"
    );
}

/// Verifies: REQ-RT-010/AC1
///
/// The active runtime is left alone only while the process holds what the config gives now:
/// another env, preset or command line is a restart.
#[tokio::test]
async fn use_of_the_active_runtime_restarts_for_a_changed_env_preset_or_argument() {
    let r = rig();
    r.apply("M1").await;
    use_after(&r, |c| {
        let env = &mut c.runtimes.get_mut("r1").unwrap().env;
        env.insert("GGML_USE_MARK".into(), "1".into());
    })
    .await;
    use_after(&r, |c| {
        let globals = &mut c.runtimes.get_mut("r1").unwrap().preset_globals;
        globals.insert("threads".into(), "3".into());
    })
    .await;
    use_after(&r, |c| {
        let params = &mut c.profiles.get_mut("M2").unwrap().params;
        params.insert("ctx_size".into(), 1024.into());
    })
    .await;
    let has = r
        .inst
        .runtime_facts("r1")
        .await
        .unwrap()
        .caps
        .has("no_autoload");
    use_after(&r, |c| {
        let overrides = &mut c.runtimes.get_mut("r1").unwrap().capability_overrides;
        overrides.insert("no_autoload".into(), !has);
    })
    .await;
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1
///
/// A change that the process does not hold stays a no-op, also with a resident profile that
/// has an env of its own.
#[tokio::test]
async fn use_of_the_active_runtime_stays_a_no_op_when_the_process_would_be_the_same() {
    let r = rig();
    r.apply("E1").await;
    let pid = r.inst.main_pid().await;
    r.mutate(|c| {
        c.runtimes.get_mut("r1").unwrap().branch = Some("another".into());
        c.profiles.get_mut("M1").unwrap().description = Some("text".into());
        let overrides = &mut c.runtimes.get_mut("r1").unwrap().capability_overrides;
        overrides.insert("rerank".into(), true);
    });
    let p = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(p.change, Change::None);
    let rep = execute(&r.inst, &p, false).await.unwrap();
    assert_eq!(rep.pid_after, pid);
    assert_eq!(r.starts("r1"), 1);
    r.stop().await;
}

/// Verifies: REQ-RT-010/AC1, REQ-CLI-001/AC1
///
/// Through the CLI: after a reload that changed the runtime's env, `runtime use` of the active
/// runtime states a restart and does it.
#[tokio::test]
async fn cli_use_of_the_active_runtime_applies_a_reloaded_env() {
    let w = world("").await;
    let cfg = w.d.config_path();
    let text = std::fs::read_to_string(&cfg).unwrap();
    let edited = text.replacen("env = { ", "env = { GGML_USE_MARK = \"1\", ", 1);
    std::fs::write(&cfg, edited).unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
    let o = w.cli(&["runtime", "use", "r1", "--json"]);
    let said = String::from_utf8_lossy(&o.stderr).into_owned();
    assert_eq!(o.status.code(), Some(0), "{said}");
    assert_eq!(out_json(&o)["change"], "restart_process");
    assert!(said.contains("restarted as a new process"), "{said}");
    w.healthy().await;
    assert_eq!(w.starts1(), 2);
}

// ------------------------------------------------ pending_restart follows what runs (T4.3)

async fn pending(w: &World) -> Value {
    w.status().await["config"]["pending_restart"].clone()
}

/// Verifies: REQ-CFG-011/AC3
///
/// The active runtime is the one that runs, also after `runtime use`: its env, preset globals
/// and capability overrides are pending until it starts again. Those of a runtime that does
/// not run are not.
#[tokio::test]
async fn pending_restart_names_the_runtime_that_runs_now() {
    let w = world("").await;
    assert_eq!(w.cli(&["runtime", "use", "r2"]).status.code(), Some(0));
    w.healthy().await;
    let cfg = w.d.config_path();
    let text = std::fs::read_to_string(&cfg).unwrap();
    let edited = text
        .replacen("env = { ", "env = { GGML_USE_MARK = \"1\", ", 1)
        .replace(
            "[runtimes.r2]\n",
            "[runtimes.r2]\npreset_globals = { threads = \"3\" }\n\
             capability_overrides = { rerank = true }\n",
        );
    std::fs::write(&cfg, edited).unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
    assert_eq!(
        pending(&w).await,
        serde_json::json!([
            "runtimes.r2.preset_globals",
            "runtimes.r2.capability_overrides"
        ])
    );
    assert_eq!(w.cli(&["service", "restart"]).status.code(), Some(0));
    w.healthy().await;
    assert_eq!(
        pending(&w).await,
        serde_json::json!([]),
        "the new process holds them"
    );
}

/// Verifies: REQ-RT-010/AC1
///
/// The active runtime that the operator stopped, or that ended by itself, is started again, and
/// the start is stated.
#[tokio::test]
async fn use_of_a_runtime_that_does_not_run_plans_a_start() {
    let r = rig();
    r.apply("M1").await;
    r.stop().await;
    let p = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(p.change, Change::RestartProcess);
    let pid = r.run(&p, false).await.pid_after.unwrap();
    let guard = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(guard, rustix::process::Signal::TERM).unwrap();
    gone(pid).await;
    // the PID is gone before the daemon's side has published the exit
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let health = r.shared.status_fields()["runtime"]["health"].clone();
        if health.as_str().is_some_and(|h| h.starts_with("exited:")) {
            break;
        }
        assert!(
            Instant::now() < end,
            "the exit of {pid} was never reported: {health}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let p = prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(p.change, Change::RestartProcess);
    r.stop().await;
}

/// The preset of `id` as the router of runtime `r1` lists it now, asked with the key and port
/// that the daemon started it with.
async fn router_preset_of(w: &World, id: &str) -> String {
    let record = std::fs::read_to_string(&w.record1).unwrap();
    let argv = record
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .rfind(|e| e["kind"] == "argv")
        .unwrap();
    let argv: Vec<&str> = argv["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let after = |flag: &str| argv[argv.iter().position(|a| *a == flag).unwrap() + 1];
    let key = std::fs::read_to_string(after("--api-key-file")).unwrap();
    let listing: Value = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/models", after("--port")))
        .bearer_auth(key.trim())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let m = listing["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("{id} not listed: {listing}"));
    m["status"]["preset"].as_str().unwrap().to_string()
}

/// `r1` of `w` with the preset global `threads`, or without it, written and reloaded.
fn set_threads(w: &World, threads: Option<u32>) {
    let cfg = w.d.config_path();
    let text = std::fs::read_to_string(&cfg).unwrap();
    let kept: Vec<&str> = text
        .split('\n')
        .filter(|l| !l.starts_with("preset_globals"))
        .collect();
    let mut text = kept.join("\n");
    if let Some(n) = threads {
        let line = format!("[runtimes.r1]\npreset_globals = {{ threads = \"{n}\" }}\n");
        text = text.replace("[runtimes.r1]\n", &line);
    }
    std::fs::write(&cfg, text).unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
}

fn apply_profile(w: &World, id: &str) -> Option<i32> {
    w.cli(&["profile", "apply", id, "--json"]).status.code()
}

/// Verifies: REQ-CFG-011/AC3
///
/// Preset globals that the router took with a reread preset are what it holds: they are no
/// longer pending, and going back to the old value is pending again.
#[tokio::test]
async fn pending_preset_globals_follow_a_preset_that_the_router_read_again() {
    let w = world("").await;
    let listed = serde_json::json!(["runtimes.r1.preset_globals"]);
    assert_eq!(apply_profile(&w, "M1"), Some(0));
    set_threads(&w, Some(3));
    assert_eq!(pending(&w).await, listed);
    assert_eq!(apply_profile(&w, "M2"), Some(0));
    let preset = router_preset_of(&w, "M2").await;
    assert!(preset.contains("threads = 3"), "{preset}");
    assert_eq!(
        pending(&w).await,
        serde_json::json!([]),
        "the router has it"
    );
    set_threads(&w, None);
    assert_eq!(pending(&w).await, listed, "the router still holds 3");
    assert_eq!(w.starts1(), 1, "no restart happened");
}

/// Verifies: REQ-CFG-011/AC3, REQ-PROF-010/AC1
///
/// A router that did not take the new preset keeps the old record.
#[tokio::test]
async fn a_failed_reread_keeps_the_preset_globals_pending() {
    let w = world_full("ignore_reload = true\n", "", "").await;
    assert_eq!(apply_profile(&w, "M1"), Some(0));
    set_threads(&w, Some(3));
    assert_eq!(apply_profile(&w, "M2"), Some(5));
    assert_eq!(
        pending(&w).await,
        serde_json::json!(["runtimes.r1.preset_globals"])
    );
    set_threads(&w, None);
    assert_eq!(pending(&w).await, serde_json::json!([]));
}

/// A profile of `r1` whose own `threads` wins over the preset global.
const OWN_THREADS: &str = "[profiles.X_MOE]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\n\
                           ctx_size = 1024\nthreads = 5\n";

/// Verifies: REQ-CFG-011/AC3
///
/// The applied profile sets the changed global itself, so its listing looks the same whether the
/// router read the preset or not. Only another model can show it.
#[tokio::test]
async fn preset_globals_that_the_applied_model_overrides_need_another_model_as_proof() {
    for (ignore, left) in [
        (
            "ignore_reload = true\n",
            serde_json::json!(["runtimes.r1.preset_globals"]),
        ),
        ("", serde_json::json!([])),
    ] {
        let w = world_full(ignore, OWN_THREADS, "").await;
        assert_eq!(apply_profile(&w, "M1"), Some(0));
        set_threads(&w, Some(3));
        assert_eq!(apply_profile(&w, "X_MOE"), Some(0), "{ignore:?}");
        assert_eq!(pending(&w).await, left, "{ignore:?}");
    }
}

impl World {
    async fn until(&self, what: &str, mut done: impl AsyncFnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !done().await {
            assert!(Instant::now() < end, "never: {what}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Send `path`, leave while the old runtime is being stopped (it ignores SIGTERM, so the
    /// stop lasts the whole grace period).
    async fn leave_during_the_stop(&self, path: &str, body: &str) {
        let call = self.d.admin_post(path, body).await;
        self.until("the stop is under way", async || {
            self.d.log().contains("FAKE_SIGTERM_IGNORED")
        })
        .await;
        call.leave().await;
    }
}

/// Verifies: REQ-SVC-005/AC1
#[tokio::test]
async fn a_restart_finishes_when_the_client_leaves() {
    let w = world_full("ignore_sigterm = true\n", "", "").await;
    w.leave_during_the_stop("/admin/runtime/restart", "").await;
    w.until("the runtime is started again", async || w.starts1() == 2)
        .await;
    w.healthy().await;
}

/// Verifies: REQ-RT-010/AC1
#[tokio::test]
async fn a_switch_publishes_its_model_when_the_client_leaves() {
    let w = world_full("ignore_sigterm = true\n", "", "").await;
    w.leave_during_the_stop("/admin/profile/apply", r#"{"profile":"E1"}"#)
        .await;
    w.until("E1 is the resident profile", async || {
        w.status().await["resident"]["profile"] == "E1"
    })
    .await;
}

/// Verifies: REQ-RT-010/AC1
#[tokio::test]
async fn a_switch_logs_its_failure_when_the_client_leaves() {
    let w = world_full("ignore_sigterm = true\nfail_loads = [\"E1\"]\n", "", "").await;
    w.leave_during_the_stop("/admin/profile/apply", r#"{"profile":"E1"}"#)
        .await;
    w.until("the failure is logged", async || {
        w.d.log().contains(">>> SWITCH ERROR")
    })
    .await;
}

/// `derive-baseline` of `Q`, held in the runtime probe until `go` exists in the returned
/// directory; the client has not left yet.
async fn a_derive_held_in_its_probe(w: &World) -> (PathBuf, common::daemon_proc::AdminCall) {
    // the server file changes, so the next facts are probed; this probe waits for the test
    let dir = w.server1.parent().unwrap().to_path_buf();
    let d = dir.display();
    let fixtures = fixture("fake-a");
    let f = fixtures.display();
    std::fs::remove_file(&w.server1).unwrap();
    std::fs::write(
        &w.server1,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *--help*) touch {d}/probing; while [ ! -e {d}/go ]; do sleep 0.05; done; exec cat {f}/help.txt;;\n\
             *--version*) exec cat {f}/version.txt;;\n\
             esac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &w.server1,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let call =
        w.d.admin_post(
            "/admin/profile/derive-baseline",
            r#"{"profile":"Q","as":"Q_BASE"}"#,
        )
        .await;
    w.until("the probe runs", async || dir.join("probing").exists())
        .await;
    (dir, call)
}

/// Verifies: REQ-PROF-006/AC1
///
/// The client leaves while the runtime is probed for the derive: the profile is written anyway,
/// and nothing releases the edit lock before that.
#[tokio::test]
async fn a_derive_finishes_when_the_client_leaves() {
    let w = world(Q_PROFILE).await;
    let (dir, call) = a_derive_held_in_its_probe(&w).await;
    call.leave().await;
    std::fs::write(dir.join("go"), "").unwrap();
    w.until("the baseline is written and logged", async || {
        w.d.log().contains(">>> PROFILE: baseline Q_BASE")
    })
    .await;
    let config = std::fs::read_to_string(w.d.config_path()).unwrap();
    assert!(config.contains("[profiles.Q_BASE]"), "{config}");
}

/// Verifies: REQ-DMN-009/AC1
///
/// The daemon is told to stop while a change that no client waits for is still under way: its
/// config write is finished before the daemon ends.
#[tokio::test]
async fn a_shutdown_waits_for_the_config_write_of_a_change() {
    let mut w = world(Q_PROFILE).await;
    let (dir, call) = a_derive_held_in_its_probe(&w).await;
    call.leave().await;
    let pid = rustix::process::Pid::from_raw(w.d.child.id() as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    w.until("the runtime is stopped", async || {
        w.d.log().contains("Ready -> Degraded")
    })
    .await;
    // short: the held probe has its own time limit (`STARTUP_MS`)
    let early = common::daemon_proc::wait_exit(&mut w.d.child, Duration::from_millis(500));
    std::fs::write(dir.join("go"), "").unwrap();
    assert!(early.is_none(), "ended before the change: {}", w.d.log());
    let status = common::daemon_proc::wait_exit(&mut w.d.child, Duration::from_secs(20));
    assert!(status.is_some(), "never ended: {}", w.d.log());
    let config = std::fs::read_to_string(w.d.config_path()).unwrap();
    assert!(config.contains("[profiles.Q_BASE]"), "{config}");
}

/// Verifies: REQ-DMN-009/AC1
#[tokio::test]
async fn no_runtime_is_started_once_the_daemon_is_stopping() {
    let r = rig();
    r.apply("M1").await;
    let unit = r.inst.current_unit().await.unwrap();
    r.stop().await;
    let before = r.starts("r1");
    r.shared
        .stopping
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let started = r.inst.start_main(unit).await;
    assert!(started.is_err(), "{started:?}");
    assert_eq!(r.starts("r1"), before);
}

// ───────────────────────── status.resident stays true (INV-18) ─────────────────────────

impl World {
    async fn admin_post(&self, path: &str) {
        let token =
            std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
        let r = reqwest::Client::new()
            .post(self.d.url(path))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}: {}", self.d.log());
    }

    async fn resident(&self) -> Value {
        self.status().await["resident"]["profile"].clone()
    }

    async fn resident_becomes(&self, want: Value, what: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while self.resident().await != want {
            assert!(Instant::now() < end, "{what}: {}", self.status().await);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn cli_ok(&self, args: &[&str]) {
        let o = self.cli(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", text(&o));
    }

    /// The admin event stream, read until `needle` was sent.
    async fn events(&self) -> Events {
        let token =
            std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
        let r = reqwest::Client::new()
            .get(self.d.url("/admin/events"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        Events(r, String::new())
    }

    async fn ensure(&self, profile: &str) -> u16 {
        reqwest::Client::new()
            .post(self.d.url("/v1/ensure"))
            .json(&serde_json::json!({ "profile": profile }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    /// A call to the runtime behind the daemon's back, with the runtime's own key.
    async fn behind_the_back(&self, path: &str, body: Value) {
        let key =
            std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/runtime.key")).unwrap();
        let port = self.upstream();
        let r = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{port}{path}"))
            .bearer_auth(key.trim())
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }
}

struct Events(reqwest::Response, String);

impl Events {
    async fn until(&mut self, needle: &str) {
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            while !self.1.contains(needle) {
                let c = self.0.chunk().await.unwrap().expect("the stream ended");
                self.1.push_str(&String::from_utf8_lossy(&c));
            }
        })
        .await;
        assert!(found.is_ok(), "no {needle} in {}", self.1);
        let at = self.1.find(needle).unwrap() + needle.len();
        self.1.drain(..at);
    }
}

const NO_MODEL: &str = "\"kind\":\"active_model\",\"profile\":null";

/// INV-18: a runtime that ended holds no model, whichever way it ended.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_resident_once_the_runtime_has_ended() {
    let w = world("").await;
    let apply = |w: &World| w.cli_ok(&["profile", "apply", "M1", "--json"]);
    let mut events = w.events().await;

    apply(&w);
    w.resident_becomes("M1".into(), "after apply").await;
    events
        .until("\"kind\":\"active_model\",\"profile\":\"M1\"")
        .await;
    w.cli_ok(&["service", "stop", "--yes"]);
    assert_eq!(w.resident().await, Value::Null, "after stop");
    assert_eq!(w.status().await["resident"]["since"], Value::Null);
    events.until(NO_MODEL).await;

    w.cli_ok(&["service", "start"]);
    w.healthy().await;
    apply(&w);
    w.cli_ok(&["service", "restart"]);
    assert_eq!(w.resident().await, Value::Null, "after restart");
    events.until(NO_MODEL).await;

    w.healthy().await;
    apply(&w);
    w.cli_ok(&["runtime", "use", "r2", "--json"]);
    assert_eq!(w.resident().await, Value::Null, "after runtime use");
    events.until(NO_MODEL).await;

    w.cli_ok(&["runtime", "use", "r1", "--json"]);
    w.healthy().await;
    apply(&w);
    w.admin_post("/admin/runtime/emergency-stop").await;
    assert_eq!(w.resident().await, Value::Null, "after emergency stop");
    events.until(NO_MODEL).await;
}

/// INV-18: a crashed runtime holds no model.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_resident_after_a_crash() {
    let w = world_with(
        "",
        "[routes.\"GET /end-now\"]\nkind = \"crash_after\"\nchunks = 0\n",
    )
    .await;
    w.cli_ok(&["profile", "apply", "M1", "--json"]);
    w.resident_becomes("M1".into(), "after apply").await;
    let key = std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/runtime.key")).unwrap();
    // the fake ends on this request, which the daemon never makes: an exit nothing asked for
    let crash = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/end-now", w.upstream()))
        .bearer_auth(key.trim())
        .send()
        .await;
    drop(crash);
    w.resident_becomes(Value::Null, "after a crash").await;
}

/// INV-18: a load that evicted the old model and then failed leaves nothing resident.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_switch_load_leaves_nothing_resident() {
    let fails = "[profiles.F]\nruntime = \"r1\"\nmodel = \"/m/f.gguf\"\nctx_size = 1024\n";
    let w = world_full("fail_loads = [\"F\"]\n", fails, "[[models]]\nid = \"F\"\n").await;
    w.cli_ok(&["profile", "apply", "M1", "--json"]);
    w.resident_becomes("M1".into(), "after apply").await;
    let o = w.cli(&["profile", "apply", "F", "--json"]);
    assert_ne!(o.status.code(), Some(0), "{}", text(&o));
    assert_eq!(w.resident().await, Value::Null);
}

/// INV-18: a failed load keeps the old model only while the router still lists it.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_request_load_keeps_only_what_the_router_lists() {
    // `GONE` is a profile whose load the router refuses: it does not know the id
    let gone = "[profiles.GONE]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\n\
                ctx_size = 1024\nest_vram_gb = 0.1\nest_ram_gb = 0.1\n";
    let w = world(gone).await;
    assert_eq!(w.ensure("M1").await, 200, "{}", w.d.log());
    assert_eq!(w.resident().await, "M1");
    assert_ne!(w.ensure("GONE").await, 200);
    assert_eq!(w.resident().await, "M1", "the router still lists M1");

    w.behind_the_back("/models/unload", serde_json::json!({ "model": "M1" }))
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await; // the fake's unload only signals
    assert_ne!(w.ensure("GONE").await, 200);
    assert_eq!(w.resident().await, Value::Null, "the router holds nothing");
}

/// A runtime `r3` with no router that runs `server`, and its profile `S1`. Its files are in
/// `dir`; each start of it adds a line to `r3.jsonl` there.
fn no_router_runtime(dir: &ShortDir, server: &Path) -> String {
    let help = std::fs::read_to_string(fixture("fake-a/help.txt")).unwrap();
    let help: String = help
        .lines()
        .filter(|l| !l.contains("--models-"))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(dir.0.join("help.txt"), help).unwrap();
    std::fs::write(dir.0.join("s.toml"), "[[models]]\nid = \"S1\"\n").unwrap();
    std::fs::write(dir.0.join("r3.jsonl"), "").unwrap();
    format!(
        "[runtimes.r3]\ntype = \"llama.cpp\"\nserver = {server}\n\
         env = {{ FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {} }}\n\n\
         [profiles.S1]\nruntime = \"r3\"\nmodel = \"@DIR@/models/m1.gguf\"\nctx_size = 1024\n\
         est_vram_gb = 0.1\nest_ram_gb = 0.1\n",
        q(&dir.0.join("s.toml")),
        q(&dir.0.join("r3.jsonl")),
        q(&dir.0.join("help.txt")),
        q(&fixture("fake-a/version.txt")),
        server = q(server),
    )
}

/// The right profile is resident on a runtime with no router, from the apply on.
#[tokio::test(flavor = "multi_thread")]
async fn an_apply_on_a_runtime_with_no_router_names_its_profile() {
    let single = ShortDir::new("nr");
    let w = world(&no_router_runtime(&single, fake_bin())).await;
    let mut events = w.events().await;
    w.cli_ok(&["profile", "apply", "S1", "--json"]);
    w.resident_becomes("S1".into(), "after apply").await;
    events
        .until("\"kind\":\"active_model\",\"profile\":\"S1\"")
        .await;
    w.cli_ok(&["service", "stop", "--yes"]);
    assert_eq!(w.resident().await, Value::Null, "after stop");
    events.until(NO_MODEL).await;
}

// ───────────────────── a request for a profile of another env group ──────────────────────

impl World {
    async fn ensure_answer(&self, profile: &str) -> (u16, Value) {
        let r = reqwest::Client::new()
            .post(self.d.url("/v1/ensure"))
            .json(&serde_json::json!({ "profile": profile }))
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn chat(&self, model: &str) -> u16 {
        let body = serde_json::json!({
            "model": model, "messages": [{"role": "user", "content": "hi"}]
        });
        reqwest::Client::new()
            .post(self.d.url("/v1/chat/completions"))
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

/// Verifies: REQ-PROF-011/AC1
///
/// `agent -> prefetch -> agent` by requests only: each request for a profile of another env
/// group restarts the runtime as that resident unit, and its model is then served.
#[tokio::test(flavor = "multi_thread")]
async fn requests_alone_switch_between_env_groups() {
    let w = world("").await;
    let (code, v) = w.ensure_answer("M1").await;
    assert_eq!((code, &v["status"]), (200, &"loaded".into()), "{v}");
    let starts = w.starts1();
    let (code, v) = w.ensure_answer("E1").await;
    assert_eq!(
        (code, &v["status"]),
        (200, &"loaded".into()),
        "{v}\n{}",
        w.d.log()
    );
    assert_eq!(w.starts1(), starts + 1, "a new process for the other env");
    assert_eq!(w.resident().await, "E1");
    assert_eq!(w.chat("M1").await, 200, "{}", w.d.log());
    assert_eq!(w.starts1(), starts + 2);
    assert_eq!(w.resident().await, "M1");
    // the same group again: no new process
    assert_eq!(w.chat("M2").await, 200, "{}", w.d.log());
    assert_eq!(w.starts1(), starts + 2);
}

/// Two requests for different env groups at the same time: both are served.
#[tokio::test(flavor = "multi_thread")]
async fn requests_for_two_env_groups_at_once_are_both_served() {
    let w = world("").await;
    let both = async { tokio::join!(w.chat("E1"), w.chat("M1"), w.chat("E2")) };
    let (a, b, c) = tokio::time::timeout(Duration::from_secs(90), both)
        .await
        .expect("no deadlock");
    assert_eq!((a, b, c), (200, 200, 200), "{}", w.d.log());
}

/// A request that needs a restart waits for the active stream, which arrives whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_never_cuts_an_active_stream() {
    let gate = Gate::new();
    let w = world_full(&gate.scenario(), "", &slow_chat(8, 600)).await;
    let stream = start_stream(&w).await;
    let starts = w.starts1();
    let ensure = w.ensure_answer("E1");
    tokio::pin!(ensure);
    let early = tokio::time::timeout(Duration::from_millis(1500), &mut ensure).await;
    assert!(early.is_err(), "it did not wait: {early:?}");
    assert_eq!(w.starts1(), starts, "a restart while a stream was active");
    gate.release();
    let (text, failed) = stream.await.unwrap();
    assert!(!failed && text.contains("[DONE]"), "cut: {text}");
    assert_eq!(text.matches("\"content\":\"x\"").count(), 8, "{text}");
    let (code, v) = ensure.await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(w.starts1(), starts + 1);
}

/// An operator's stop wins over a request that waits to restart the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_wins_over_a_request_that_waits_to_switch() {
    let gate = Gate::new();
    let w = world_full(&gate.scenario(), "", &slow_chat(8, 600)).await;
    let _stream = start_stream(&w).await;
    let starts = w.starts1();
    let ensure = w.ensure_answer("E1");
    tokio::pin!(ensure);
    let early = tokio::time::timeout(Duration::from_millis(1500), &mut ensure).await;
    assert!(early.is_err(), "it did not wait: {early:?}");
    w.cli_ok(&["service", "stop", "--yes"]);
    let (code, v) = tokio::time::timeout(Duration::from_secs(20), ensure)
        .await
        .expect("the request ends");
    assert_eq!(code, 502, "{v}");
    gate.release();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(w.starts1(), starts, "started behind the stop");
}

/// The operator chose the runtime: a request never changes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_a_profile_of_another_runtime_is_refused() {
    let w = world("").await;
    assert_eq!(w.ensure_answer("M1").await.0, 200);
    let starts = w.starts1();
    let (code, v) = w.ensure_answer("X1").await;
    assert_eq!(code, 404, "{v}");
    assert_eq!(v["error"]["code"], "MODEL_NOT_FOUND", "{v}");
    let said = v["error"]["message"].as_str().unwrap();
    for part in ["X1", "r2", "r1", "lazyllama profile apply X1"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(w.chat("X1").await, 404);
    let stream = reqwest::get(w.d.url("/v1/ensure/stream?profile=X1"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(stream.contains("lazyllama profile apply X1"), "{stream}");
    assert_eq!(w.starts1(), starts);
    assert_eq!(w.resident().await, "M1", "nothing was loaded or stopped");
    assert_eq!(w.status().await["runtime"]["id"], "r1");
}

/// A target that the preflight refuses changes nothing, and the answer says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_group_fails_the_preflight_changes_nothing() {
    let bad = "[profiles.BAD]\nruntime = \"r1\"\nmodel = \"@DIR@/models/m1.gguf\"\n\
               ctx_size = 1024\nest_vram_gb = 0.1\nest_ram_gb = 0.1\n\
               extra_args = [\"--no-such-flag\"]\nprocess_env = { GGML_PROFILE_MARK = \"bad\" }\n";
    let w = world(bad).await;
    assert_eq!(w.ensure_answer("M1").await.0, 200);
    let starts = w.starts1();
    let (code, v) = w.ensure_answer("BAD").await;
    assert_eq!(code, 422, "{v}");
    // a flag that the help does not list is named by its place
    assert!(v.to_string().contains("extra_args entry 1"), "{v}");
    assert_eq!(w.starts1(), starts);
    assert_eq!(w.resident().await, "M1");
}

/// Helpers are no part of the resident unit: a switch for a request leaves them running.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_for_a_request_keeps_the_helpers() {
    let helper = format!(
        "[helpers.emb]\nrole = \"embedding\"\nruntime = \"r1\"\n\
         model = \"@DIR@/models/m1.gguf\"\nport = {}\n",
        free_port()
    );
    let w = world(&helper).await;
    let ready = async || {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let h = w.status().await["helpers"].clone();
            if h.to_string().contains("\"ready\"") {
                return h;
            }
            assert!(Instant::now() < end, "never ready: {h}\n{}", w.d.log());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let before = ready().await;
    assert_eq!(w.ensure_answer("E1").await.0, 200, "{}", w.d.log());
    assert_eq!(ready().await, before, "the helper was restarted");
}

/// `daemon.preload_profile` of another env group starts in its own group.
#[tokio::test(flavor = "multi_thread")]
async fn a_preload_profile_of_another_env_group_is_loaded() {
    let mut w = world("").await;
    let path = w.d.config_path();
    let cfg = std::fs::read_to_string(&path).unwrap().replace(
        "default_runtime = \"r1\"",
        "default_runtime = \"r1\"\npreload_profile = \"E1\"",
    );
    std::fs::write(&path, cfg).unwrap();
    w.d.respawn();
    assert_eq!(w.d.wait_healthz(Duration::from_secs(15)).await, 200);
    let end = Instant::now() + Duration::from_secs(40);
    loop {
        let s = w.status().await;
        if s["startup_residency"] == "preloaded" {
            assert_eq!(s["resident"]["profile"], "E1", "{s}");
            return;
        }
        assert!(
            s["startup_residency"] != "preload_failed" && Instant::now() < end,
            "{s}\n{}",
            w.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ───────────────────────────────────── the post-start API probe ──────────────────────────

impl World {
    /// The capability `name` of `runtime` as `runtime list` shows it, once it has one.
    async fn listed_capability(&self, runtime: &str, name: &str) -> Value {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let v = out_json(&self.cli(&["runtime", "list", "--json"]));
            let rows = v["runtimes"].as_array().unwrap();
            let row = rows.iter().find(|r| r["id"] == runtime).unwrap();
            let c = row["capabilities"][name].clone();
            if c["provenance"] == "probe:api" {
                return c;
            }
            assert!(
                Instant::now() < end,
                "never probed: {row}\n{}",
                self.d.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Verifies: REQ-RT-003/AC1
///
/// The healthy main runtime is asked once, with its key, and `runtime list` shows what its API
/// answered, with that provenance. The runtime that does not run has no such record.
#[tokio::test(flavor = "multi_thread")]
async fn the_running_runtime_s_api_is_probed_and_listed() {
    let w = world("").await;
    assert_eq!(w.ensure_answer("M1").await.0, 200);
    let load = w.listed_capability("r1", "model_load_api").await;
    assert_eq!(load["present"], true, "{load}");
    let v = out_json(&w.cli(&["runtime", "list", "--json"]));
    let other = v["runtimes"].as_array().unwrap();
    let other = other.iter().find(|r| r["id"] == "r2").unwrap();
    assert!(!other.to_string().contains("probe:api"), "{other}");
    let record = std::fs::read_to_string(&w.record1).unwrap();
    let asked: Vec<Value> = record
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .filter(|e: &Value| e["kind"] == "request" && e["path"] == "/metrics")
        .collect();
    assert_eq!(asked.len(), 1, "asked once: {asked:?}");
    assert_eq!(asked[0]["has_authorization"], true);
}

/// An API that does not answer the probe is a line in the log, and the start stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_api_probe_is_only_a_log_line() {
    let faults = "[routes.\"GET /models\"]\nkind = \"status\"\ncode = 500\n";
    let w = world_full("", "", faults).await;
    let load = w.listed_capability("r1", "model_load_api").await;
    assert_eq!(load["present"], false, "{load}");
    assert!(w.d.log().contains("API probe"), "{}", w.d.log());
    assert_eq!(w.status().await["daemon_state"], "READY", "{}", w.d.log());
}

/// The runtime is checked again after the wait: a reload meanwhile may have moved the profile
/// to another runtime, and a request never changes the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_during_the_wait_cannot_make_a_request_change_the_runtime() {
    let gate = Gate::new();
    let w = world_full(&gate.scenario(), "", &slow_chat(8, 600)).await;
    let stream = start_stream(&w).await;
    let starts = w.starts1();
    let ensure = w.ensure_answer("E1");
    tokio::pin!(ensure);
    let early = tokio::time::timeout(Duration::from_millis(1500), &mut ensure).await;
    assert!(early.is_err(), "it did not wait: {early:?}");
    let path = w.d.config_path();
    let cfg = std::fs::read_to_string(&path).unwrap();
    let moved = cfg.replacen(
        "[profiles.E1]\nruntime = \"r1\"",
        "[profiles.E1]\nruntime = \"r2\"",
        1,
    );
    assert_ne!(moved, cfg, "{cfg}");
    std::fs::write(&path, moved).unwrap();
    assert_eq!(w.cli(&["config", "reload"]).status.code(), Some(0));
    gate.release();
    let (code, v) = ensure.await;
    assert_eq!(code, 404, "{v}\n{}", w.d.log());
    assert!(v.to_string().contains("lazyllama profile apply E1"), "{v}");
    let (text, failed) = stream.await.unwrap();
    assert!(!failed && text.contains("[DONE]"), "{text}");
    assert_eq!(w.starts1(), starts, "the runtime was restarted");
    let other = w.record1.with_file_name("r2.jsonl");
    let other = std::fs::read_to_string(other).unwrap_or_default();
    assert!(!other.contains("\"kind\":\"argv\""), "r2 was started");
    assert_eq!(w.status().await["runtime"]["id"], "r1");
    assert_eq!(w.chat("M1").await, 200, "{}", w.d.log());
    assert_eq!(w.starts1(), starts, "the runtime was restarted");
}

#[derive(Default)]
struct Calls {
    capabilities: AtomicUsize,
    fingerprint: AtomicUsize,
    validate: AtomicUsize,
    refuse: AtomicBool,
}

/// The real backend, counting what the manager asks it; `refuse` makes it refuse every profile.
struct Counting(Arc<dyn Backend>, Arc<Calls>);

impl Backend for Counting {
    fn id(&self) -> &str {
        self.0.id()
    }
    fn executable(&self) -> &Path {
        self.0.executable()
    }
    fn capabilities<'a>(
        &'a self,
        env: &'a EffectiveEnv,
        def: Option<&'a RuntimeDef>,
    ) -> BoxFuture<'a, Result<CapabilitySet, CapabilityProbeError>> {
        self.1.capabilities.fetch_add(1, SeqCst);
        self.0.capabilities(env, def)
    }
    fn fingerprint<'a>(
        &'a self,
        def: &'a RuntimeDef,
        caps: &'a CapabilitySet,
    ) -> BoxFuture<'a, Fingerprint> {
        self.1.fingerprint.fetch_add(1, SeqCst);
        self.0.fingerprint(def, caps)
    }
    fn validate_profile(
        &self,
        p: &Profile,
        def: Option<&RuntimeDef>,
        caps: &CapabilitySet,
        mode: ServeMode,
    ) -> Result<ResolvedArgs, CapabilityError> {
        self.1.validate.fetch_add(1, SeqCst);
        if self.1.refuse.load(SeqCst) {
            return Err(CapabilityError {
                code: "RUNTIME_CAPABILITY_MISSING",
                params: vec!["veto".into()],
                reasons: vec!["veto: the backend refuses".into()],
            });
        }
        self.0.validate_profile(p, def, caps, mode)
    }
    fn start<'a>(&'a self, spec: &'a LaunchSpec) -> BoxFuture<'a, Result<Running, StartError>> {
        self.0.start(spec)
    }
    fn stop<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Result<(), StopError>> {
        self.0.stop(r)
    }
    fn health<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Health> {
        self.0.health(r)
    }
}

fn counted() -> (Rig, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    let c = calls.clone();
    let r = rig_wrapped("", move |b| Arc::new(Counting(b, c.clone())));
    (r, calls)
}

/// Verifies: REQ-RT-001/AC1
///
/// Capabilities, fingerprint and profile validation reach the manager through the backend: the
/// numbers of calls are exact, so a use that goes beside the trait changes one of them.
#[tokio::test]
async fn the_manager_probes_and_validates_through_the_backend() {
    let (r, calls) = counted();
    // (capabilities, fingerprint, validate_profile)
    let now = || {
        (
            calls.capabilities.load(SeqCst),
            calls.fingerprint.load(SeqCst),
            calls.validate.load(SeqCst),
        )
    };
    let unit = r.inst.unit_for("r1", Some("M1")).unwrap();
    // each start: one probe, one fingerprint, and the two profiles of its env group
    r.inst.start_main(unit.clone()).await.unwrap();
    assert_eq!(now(), (1, 1, 2), "the first start");
    r.inst.stop_main().await.unwrap();
    r.inst.start_main(unit).await.unwrap();
    assert_eq!(now(), (2, 2, 4), "the second start");
    let facts = r.inst.runtime_facts("r1").await.unwrap();
    assert!(facts.fingerprint.server_sha256.value.is_some());
    assert_eq!(now(), (2, 2, 4), "a cached probe is not run again");
    // the profile itself, then the preflight of its group
    prepare_profile(&r.inst, "M2").await.unwrap();
    assert_eq!(now(), (2, 2, 7), "profile apply");
    // the three profiles of the runtime, the preflight, and the look at what the process holds
    prepare_runtime(&r.inst, "r1").await.unwrap();
    assert_eq!(now(), (2, 2, 14), "runtime use");
    r.stop().await;
}

/// Verifies: REQ-RT-001/AC1
///
/// The backend's refusal of a profile is the manager's: nothing is started.
#[tokio::test]
async fn a_profile_the_backend_refuses_is_not_started() {
    let (r, calls) = counted();
    calls.refuse.store(true, SeqCst);
    let e = prepare_profile(&r.inst, "M1")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("veto: the backend refuses"), "{e}");
    let unit = r.inst.unit_for("r1", Some("M1")).unwrap();
    let e = r.inst.start_main(unit).await.unwrap_err().to_string();
    assert!(e.contains("veto: the backend refuses"), "{e}");
    assert_eq!(r.starts("r1"), 0);
}

/// Verifies: REQ-PROF-009/AC1, REQ-PROF-003/AC1
///
/// The build is part of the resolved profile: another binary under the same profile is another
/// resolved profile, and applying it starts a new process.
#[tokio::test]
async fn another_binary_under_the_same_profile_is_a_change() {
    let w = world("").await;
    let apply = || out_json(&w.cli(&["profile", "apply", "M1", "--json"]));
    let shown = || out_json(&w.cli(&["profile", "show", "M1", "--json"]))["resolved"].clone();
    apply();
    w.healthy().await;
    assert_eq!(apply()["change"], "none");
    let before = shown();
    let build = &before["fingerprint"];
    assert_eq!(build["commit"]["value"], COMMIT, "{before}");
    assert_eq!(
        build["server_sha256"]["value"],
        sha256_hex(&w.server1),
        "{before}"
    );

    w.rebuild();

    let after = shown();
    assert_eq!(
        after["fingerprint"]["server_sha256"]["value"],
        sha256_hex(&w.server1),
        "{after}"
    );
    assert_ne!(after["resolved_hash"], before["resolved_hash"]);
    assert_eq!(after["args"], before["args"]);
    let v = apply();
    assert_eq!(v["change"], "restart_process", "{v}\n{}", w.d.log());
    w.healthy().await;
    assert_eq!(w.starts1(), 2, "{}", w.d.log());
    assert_eq!(apply()["change"], "none");
}

impl World {
    /// A rebuild of `r1` replaces its file; the running process keeps its own bytes.
    fn rebuild(&self) {
        let new = self.server1.with_extension("new");
        let mut bytes = std::fs::read(&self.server1).unwrap();
        bytes.extend_from_slice(b"rebuilt");
        std::fs::copy(&self.server1, &new).unwrap();
        std::fs::write(&new, bytes).unwrap();
        std::fs::rename(&new, &self.server1).unwrap();
    }

    fn change_of(&self, profile: &str) -> Value {
        let v = out_json(&self.cli(&["profile", "apply", profile, "--json"]));
        v["change"].clone()
    }
}

/// Verifies: REQ-PROF-009/AC1
///
/// The first apply after a rebuild restarts the runtime, also of a profile that nothing applied,
/// and what it records is of the new build.
#[tokio::test]
async fn the_first_apply_after_a_rebuild_restarts() {
    let w = world("").await;
    w.rebuild();
    assert_eq!(w.change_of("M1"), "restart_process", "{}", w.d.log());
    w.healthy().await;
    assert_eq!(w.starts1(), 2, "{}", w.d.log());
    assert_eq!(w.change_of("M1"), "none", "{}", w.d.log());

    // another profile is applied, then this one after a rebuild
    assert_eq!(w.change_of("M2"), "reload_model");
    w.rebuild();
    assert_eq!(w.change_of("M1"), "restart_process", "{}", w.d.log());
    w.healthy().await;
    assert_eq!(w.change_of("M1"), "none", "{}", w.d.log());
}

/// Verifies: REQ-PROF-009/AC1, REQ-PROF-003/AC1
///
/// A restart for another reason records the build of the new process too.
#[tokio::test]
async fn a_restart_after_a_rebuild_records_the_new_build() {
    let w = world("").await;
    assert_eq!(w.change_of("M1"), "reload_model");
    w.rebuild();
    assert_eq!(w.change_of("E1"), "restart_process", "{}", w.d.log());
    w.healthy().await;
    assert_eq!(w.change_of("E1"), "none", "{}", w.d.log());
}

/// Verifies: REQ-PROF-009/AC1
///
/// A rebuild in place wins over a changed model value: the old process cannot run the new
/// build. A tuner change says so before it is made.
#[tokio::test]
async fn a_rebuild_with_a_changed_value_restarts() {
    let w = world("").await;
    assert_eq!(w.change_of("M1"), "reload_model");
    w.rebuild();
    let text = std::fs::read_to_string(w.d.config_path()).unwrap();
    let changed = text.replacen("ctx_size = 4096", "ctx_size = 1024", 1);
    assert_ne!(text, changed);
    std::fs::write(w.d.config_path(), changed).unwrap();
    assert!(w.cli(&["config", "reload"]).status.success());
    assert_eq!(w.change_of("M1"), "restart_process", "{}", w.d.log());
}

/// Verifies: REQ-PROF-003/AC2
///
/// After a rebuild the tuner's answer says that a change of the resident profile restarts, so
/// that the TUI can ask for it in those words.
#[tokio::test]
async fn the_tuner_view_says_that_a_change_restarts_after_a_rebuild() {
    let w = world("").await;
    assert_eq!(w.change_of("M1"), "reload_model");
    let restarts = async || {
        let token =
            std::fs::read_to_string(w.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
        let v: Value = reqwest::Client::new()
            .get(w.d.url("/admin/tuner?profile=M1"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(v["resident"], true, "{v}");
        v["restarts_on_change"].clone()
    };
    assert_eq!(restarts().await, Value::Null);
    w.rebuild();
    assert_eq!(restarts().await, true, "{}", w.d.log());
}

/// Verifies: REQ-PROF-003/AC1
///
/// With no router, the apply of the profile that already runs unchanged changes nothing. A
/// changed value, a rebuild or a stopped runtime still start a new process.
#[tokio::test]
async fn an_unchanged_apply_on_a_runtime_with_no_router_changes_nothing() {
    let single = ShortDir::new("nr");
    let server = single.0.join("llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    let w = world(&no_router_runtime(&single, &server)).await;
    let starts = || {
        std::fs::read_to_string(single.0.join("r3.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"kind\":\"argv\""))
            .count()
    };
    let applied = async |want: &str| {
        assert_eq!(w.change_of("S1"), want, "{}", w.d.log());
        w.healthy().await;
        w.resident_becomes("S1".into(), "after apply").await;
    };
    applied("restart_process").await;
    let before = starts();
    applied("none").await;
    applied("none").await;
    assert_eq!(starts(), before, "{}", w.d.log());

    let text = std::fs::read_to_string(w.d.config_path()).unwrap();
    let changed = text.replace("m1.gguf\"\nctx_size = 1024", "m1.gguf\"\nctx_size = 512");
    assert_ne!(text, changed);
    std::fs::write(w.d.config_path(), changed).unwrap();
    w.cli_ok(&["config", "reload"]);
    applied("restart_process").await;
    applied("none").await;

    let new = server.with_extension("new");
    let mut bytes = std::fs::read(&server).unwrap();
    bytes.extend_from_slice(b"rebuilt");
    std::fs::copy(&server, &new).unwrap();
    std::fs::write(&new, bytes).unwrap();
    std::fs::rename(&new, &server).unwrap();
    applied("restart_process").await;
    applied("none").await;

    w.cli_ok(&["service", "stop", "--yes"]);
    applied("restart_process").await;
}
