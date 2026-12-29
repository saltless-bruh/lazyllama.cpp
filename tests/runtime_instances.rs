#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.4: the Backend trait, the main instance, the resident unit and the hermetic env, driven
//! through the real runtime guard against `fake-llama-server` (no mocks of our own code).
mod common;

use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::{fake_bin, live_with_marker};
use lazyllama::config::{ConfigV2, Env, Profile, RuntimeDef, parse_v2};
use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
use lazyllama::proxy::UpstreamState;
use lazyllama::runtime::backend::{Backend, BoxFuture, CapabilityProbeError, Health};
use lazyllama::runtime::capability::CapabilitySet;
use lazyllama::runtime::env;
use lazyllama::runtime::fingerprint::Fingerprint;
use lazyllama::runtime::instances::{Instances, LoadPath, MainCfg, ResidentUnit};
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::process::Spawner;
use lazyllama::runtime::resolved::ResolvedArgs;
use lazyllama::runtime::resolved::resolve_profile;
use lazyllama::runtime::validate::{CapabilityError, ServeMode};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEY: &str = "test-key";
/// The runtime ids and profile ids of the rig config.
const R1: &str = "r1";
const R2: &str = "r2";

struct Rig {
    dir: ShortDir,
    inst: Arc<Instances>,
    shared: Arc<Shared>,
    cfg: ConfigV2,
    port: u16,
    marker: String,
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

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

/// A script that records its exact environment, then becomes the fake runtime.
fn env_recording_server(dir: &Path) -> PathBuf {
    let script = dir.join("llama-server");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n/usr/bin/env > \"$0.env\"\nexec {} \"$@\"\n",
            fake_bin().display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn config_text(dir: &Path, server: &Path, scenario: &str, runtime_env: &str) -> String {
    let scen = dir.join("scenario.toml");
    std::fs::write(&scen, scenario).unwrap();
    let rec = dir.join("record.jsonl");
    std::fs::write(&rec, "").unwrap();
    let fake_env = format!("FAKE_SCENARIO = {}, FAKE_RECORD = {}", q(&scen), q(&rec));
    format!(
        "schema_version = 2\n\n\
         [runtimes.{R1}]\ntype = \"llama.cpp\"\nserver = {s}\nenv = {{ {fake_env}{runtime_env} }}\n\n\
         [runtimes.{R2}]\ntype = \"llama.cpp\"\nserver = {s}\nenv = {{ {fake_env}, GGML_CUDA_FORCE_MMQ = \"1\" }}\n\n\
         [profiles.A]\nruntime = \"{R1}\"\nmodel = \"/m/a.gguf\"\nctx_size = 4096\n\
         extra_args = [\"--no-warmup\"]\nprocess_env = {{ GGML_PROFILE_MARK = \"a\" }}\n\n\
         [profiles.B]\nruntime = \"{R2}\"\nmodel = \"/m/b.gguf\"\nhost_register = true\n",
        s = q(server),
    )
}

fn parse(text: &str) -> ConfigV2 {
    let env = |k: &str| (k == "HOME").then(|| "/home/t".to_string());
    let e: Env = &env;
    parse_v2(text, Path::new("/cfg/config.toml"), e).unwrap()
}

fn rig_with(daemon_env: &[(&str, &str)], runtime_env: &str, scenario: &str, script: bool) -> Rig {
    rig_full(daemon_env, runtime_env, scenario, script, None)
}

/// Every backend wraps the real one; `stuck` makes its `stop` time out.
fn rig_wrapping(stuck: Arc<std::sync::atomic::AtomicBool>) -> Rig {
    rig_full(&[("PATH", "/usr/bin:/bin")], "", "", false, Some(stuck))
}

fn rig_full(
    daemon_env: &[(&str, &str)],
    runtime_env: &str,
    scenario: &str,
    script: bool,
    stuck: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Rig {
    let dir = ShortDir::new("ri");
    let server = if script {
        env_recording_server(&dir.0)
    } else {
        fake_bin().to_path_buf()
    };
    let cfg = parse(&config_text(&dir.0, &server, scenario, runtime_env));
    let ini = dir.0.join("router.ini");
    std::fs::write(&ini, "[A]\nmodel = a.gguf\n").unwrap();
    let key_file = dir.0.join("runtime.key");
    std::fs::write(&key_file, KEY).unwrap();
    let port = free_port();
    let shared = shared();
    let spawner = Spawner::start().unwrap();
    let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
    for (id, def) in &cfg.runtimes {
        let real = LlamaCpp::new(
            id,
            def.server.clone(),
            PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
            spawner.clone(),
            200,
        )
        .unwrap();
        let backend: Arc<dyn Backend> = match &stuck {
            Some(flag) => Arc::new(StuckStop {
                inner: real,
                stuck: flag.clone(),
            }),
            None => Arc::new(real),
        };
        backends.insert(id.clone(), backend);
    }
    let inst = Instances::new(
        cfg.clone(),
        backends,
        daemon_env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        MainCfg {
            port,
            router_ini: Some(ini.display().to_string()),
            state_dir: dir.0.join("state"),
            key_file,
            api_key: KEY.into(),
        },
        shared.clone(),
    )
    .unwrap();
    let marker = ini.display().to_string();
    Rig {
        dir,
        inst,
        shared,
        cfg,
        port,
        marker,
    }
}

fn rig() -> Rig {
    rig_with(&[("PATH", "/usr/bin:/bin")], "", "", false)
}

async fn up(r: &Rig) {
    let mut rx = r.inst.ready_rx();
    tokio::time::timeout(
        Duration::from_secs(15),
        rx.wait_for(|s| *s == UpstreamState::Up),
    )
    .await
    .unwrap_or_else(|_| {
        panic!(
            "runtime never became healthy:\n{:?}",
            r.shared.recent_logs()
        )
    })
    .unwrap();
}

fn records(r: &Rig) -> Vec<Value> {
    std::fs::read_to_string(r.dir.0.join("record.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn requests(r: &Rig, path: &str) -> Vec<Value> {
    records(r)
        .into_iter()
        .filter(|e| e["kind"] == "request" && e["path"] == path)
        .collect()
}

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|s| !s.rsplit_once(") ").is_some_and(|(_, t)| t.starts_with('Z')))
}

const MODELS: &str = "[[models]]\nid = \"A\"\nloaded = false\n";

/// Verifies: REQ-RT-009/AC1, REQ-RT-016/AC1, REQ-RT-017/AC1
#[tokio::test]
async fn start_health_load_unload_stop() {
    let r = rig_with(&[("PATH", "/usr/bin:/bin")], "", MODELS, false);
    let unit = r.inst.unit_for(R1, Some("A")).unwrap();
    let pid = r.inst.start_main(unit).await.unwrap();
    up(&r).await;
    assert!(alive(pid));
    // own process group (REQ-RT-009/AC1): the guard leads a group the daemon does not share
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let pgrp: u32 = stat
        .rsplit_once(") ")
        .unwrap()
        .1
        .split(' ')
        .nth(3)
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(pgrp, std::process::id());
    assert!(matches!(r.inst.main_health().await, Some(Health::Healthy)));
    assert!(r.inst.started_at().await.is_some(), "start time recorded");
    // the runtime bound the configured loopback port
    assert!(
        records(&r).iter().any(|e| e["kind"] == "argv"
            && e["argv"].to_string().contains(&format!("\"{}\"", r.port))
            && e["argv"].to_string().contains("127.0.0.1")),
        "argv names 127.0.0.1:{}",
        r.port
    );
    r.inst.load_model("A", LoadPath::NativeApi).await.unwrap();
    let load = requests(&r, "/models/load");
    assert_eq!(load.len(), 1, "{:?}", records(&r));
    r.inst.unload_model("A", LoadPath::NativeApi).await.unwrap();
    assert_eq!(requests(&r, "/models/unload").len(), 1);
    r.inst.stop_main().await.unwrap();
    assert!(!alive(pid), "guard gone");
    assert!(
        live_with_marker(&r.marker).is_empty(),
        "no runtime process left"
    );
    assert!(r.inst.main_health().await.is_none());
}

/// Verifies: REQ-RT-016/AC1
#[tokio::test]
async fn health_needs_a_live_process_and_an_ok_health_answer() {
    let sick = "[routes.\"GET /health\"]\nkind = \"status\"\ncode = 503\nbody = \"{}\"\n";
    let r = rig_with(&[("PATH", "/usr/bin:/bin")], "", sick, false);
    r.inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap();
    // the process lives but /health answers 503: not healthy
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if matches!(r.inst.main_health().await, Some(Health::Unhealthy(_)))
            && !records(&r).is_empty()
        {
            break;
        }
        assert!(Instant::now() < end, "never unhealthy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-016/AC1
#[tokio::test]
async fn an_exited_process_is_unhealthy_even_if_something_answers_health() {
    use lazyllama::runtime::launch::LaunchSpec;
    let dir = ShortDir::new("hx");
    let spawner = Spawner::start().unwrap();
    let backend = LlamaCpp::new(
        "x",
        fake_bin().to_path_buf(),
        PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
        spawner,
        200,
    )
    .unwrap();
    let port = free_port();
    let scen = dir.0.join("scenario.toml");
    std::fs::write(&scen, "").unwrap();
    let rt_env: BTreeMap<String, String> =
        [("FAKE_SCENARIO".to_string(), scen.display().to_string())].into();
    let (env, _) = env::build(&[], &rt_env, &BTreeMap::new());
    let spec = LaunchSpec {
        argv: ["--host", "127.0.0.1", "--port", &port.to_string()]
            .iter()
            .map(Into::into)
            .collect(),
        env,
        port,
        log_tag: "t".into(),
        on_line: Arc::new(|_, _| {}),
    };
    let running = backend.start(&spec).await.unwrap();
    let end = Instant::now() + Duration::from_secs(15);
    while backend.health(&running).await != Health::Healthy {
        assert!(Instant::now() < end, "never healthy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    backend.stop(&running).await.unwrap();
    // an impostor now answers /health with 200 on the same port
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else {
                return;
            };
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 512];
            let _ = c.read(&mut buf).await;
            let _ = c
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .await;
        }
    });
    assert!(matches!(
        backend.health(&running).await,
        Health::Unhealthy(_)
    ));
}

/// Verifies: REQ-RT-017/AC2
#[tokio::test]
async fn without_load_api_warm_request_loads_and_restart_unloads() {
    let r = rig_with(&[("PATH", "/usr/bin:/bin")], "", MODELS, false);
    let pid = r
        .inst
        .start_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    up(&r).await;
    r.inst.load_model("A", LoadPath::WarmRequest).await.unwrap();
    let chat = requests(&r, "/v1/chat/completions");
    assert_eq!(chat.len(), 1);
    assert!(
        requests(&r, "/models/load").is_empty(),
        "no native load call"
    );
    let body = chat[0]["body"].to_string();
    assert!(body.contains("max_tokens"), "a 1-token request: {body}");
    r.inst
        .unload_model("A", LoadPath::WarmRequest)
        .await
        .unwrap();
    up(&r).await;
    let now = r.inst.main_pid().await.unwrap();
    assert_ne!(now, pid, "unload by restart: a new process");
    assert!(!alive(pid));
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-020/AC1
#[tokio::test]
async fn unit_identity_change_restarts_with_new_pid() {
    let r = rig();
    let a = r.inst.unit_for(R1, Some("A")).unwrap();
    let p1 = r.inst.start_main(a.clone()).await.unwrap();
    assert_eq!(
        r.inst.start_main(a.clone()).await.unwrap(),
        p1,
        "same unit: same process"
    );
    let b = r.inst.unit_for(R2, Some("B")).unwrap();
    assert_ne!(a, b);
    assert_ne!(a.env_hash, b.env_hash);
    let p2 = r.inst.start_main(b.clone()).await.unwrap();
    assert_ne!(p1, p2);
    assert!(!alive(p1), "the old tree ended before the new one started");
    assert_eq!(r.inst.current_unit().await, Some(b));
    r.inst.stop_main().await.unwrap();
    assert_eq!(r.inst.current_unit().await, None);
}

/// A real `LlamaCpp` whose `stop` can be made to time out without signalling: a guard that
/// does not exit when asked, which the real guard only does if it is stuck.
struct StuckStop {
    inner: LlamaCpp,
    stuck: Arc<std::sync::atomic::AtomicBool>,
}

impl Backend for StuckStop {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn executable(&self) -> &Path {
        self.inner.executable()
    }
    fn capabilities<'a>(
        &'a self,
        env: &'a env::EffectiveEnv,
        def: Option<&'a RuntimeDef>,
    ) -> BoxFuture<'a, Result<CapabilitySet, CapabilityProbeError>> {
        self.inner.capabilities(env, def)
    }
    fn fingerprint<'a>(
        &'a self,
        def: &'a RuntimeDef,
        caps: &'a CapabilitySet,
    ) -> BoxFuture<'a, Fingerprint> {
        self.inner.fingerprint(def, caps)
    }
    fn validate_profile(
        &self,
        p: &Profile,
        def: Option<&RuntimeDef>,
        caps: &CapabilitySet,
        mode: ServeMode,
    ) -> Result<ResolvedArgs, CapabilityError> {
        self.inner.validate_profile(p, def, caps, mode)
    }
    fn start<'a>(
        &'a self,
        spec: &'a lazyllama::runtime::launch::LaunchSpec,
    ) -> lazyllama::runtime::backend::BoxFuture<
        'a,
        Result<lazyllama::runtime::backend::Running, lazyllama::runtime::backend::StartError>,
    > {
        self.inner.start(spec)
    }
    fn stop<'a>(
        &'a self,
        r: &'a lazyllama::runtime::backend::Running,
    ) -> lazyllama::runtime::backend::BoxFuture<
        'a,
        Result<(), lazyllama::runtime::backend::StopError>,
    > {
        if self.stuck.load(std::sync::atomic::Ordering::SeqCst) {
            let pid = r.pid();
            return Box::pin(async move {
                Err(lazyllama::runtime::backend::StopError::Timeout {
                    pid,
                    budget: Duration::from_millis(1),
                })
            });
        }
        self.inner.stop(r)
    }
    fn health<'a>(
        &'a self,
        r: &'a lazyllama::runtime::backend::Running,
    ) -> lazyllama::runtime::backend::BoxFuture<'a, Health> {
        self.inner.health(r)
    }
}

fn servers_alive(r: &Rig) -> usize {
    live_with_marker(&r.marker)
        .into_iter()
        .filter(|p| !common::runtime_rig::cmdline(p.pid).contains("runtime-guard"))
        .count()
}

/// Verifies: REQ-RT-020/AC1
#[tokio::test]
async fn a_stop_that_times_out_keeps_the_old_tree_tracked_and_blocks_a_second_one() {
    let stuck = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let r = rig_wrapping(stuck.clone());
    let a = r.inst.unit_for(R1, Some("A")).unwrap();
    let b = r.inst.unit_for(R2, Some("B")).unwrap();
    let p1 = r.inst.start_main(a.clone()).await.unwrap();
    up(&r).await;
    stuck.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(r.inst.stop_main().await.is_err(), "the stop timed out");
    // the daemon still tracks the old tree
    assert_eq!(r.inst.main_pid().await, Some(p1));
    assert_eq!(r.inst.current_unit().await, Some(a.clone()));
    // a start of another unit, and of the same unit, must not make a second tree
    assert!(r.inst.start_main(b.clone()).await.is_err());
    assert!(r.inst.start_main(a.clone()).await.is_err());
    assert!(r.inst.restart_main(b.clone()).await.is_err());
    assert_eq!(servers_alive(&r), 1, "still exactly one tree");
    assert!(alive(p1));
    // the old tree can be stopped now: the start goes ahead, with one tree
    stuck.store(false, std::sync::atomic::Ordering::SeqCst);
    let p2 = r.inst.start_main(b.clone()).await.unwrap();
    up(&r).await;
    assert_ne!(p1, p2);
    assert!(!alive(p1));
    assert_eq!(servers_alive(&r), 1);
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-PROF-009/AC1
#[test]
fn a_snapshot_that_cannot_be_serialized_is_an_error_not_a_constant_hash() {
    use std::os::unix::ffi::OsStringExt;
    let mut cfg = parse(&config_text(
        Path::new("/tmp"),
        Path::new("/opt/llama-server"),
        "",
        "",
    ));
    // a model path that is not UTF-8 cannot be written into the snapshot
    cfg.profiles.get_mut("A").unwrap().model =
        PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff, 0xfe]));
    let daemon: Vec<(String, String)> = vec![("PATH".into(), "/bin".into())];
    assert!(matches!(
        resolve_profile(&cfg, &daemon, "A"),
        Err(lazyllama::runtime::resolved::ResolveError::Snapshot(_))
    ));
}

/// Verifies: REQ-RT-020/AC1
#[test]
fn at_most_one_main_tree_is_ever_alive() {
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig {
        cases: 6,
        ..ProptestConfig::default()
    });
    // op: 0..4 start a unit, 4 stop, 5 restart the current unit
    runner
        .run(&proptest::collection::vec(0usize..6, 1..5), |ops| {
            let tokio_rt = tokio::runtime::Runtime::new().unwrap();
            tokio_rt.block_on(async {
                let r = rig();
                let units = [
                    r.inst.unit_for(R1, None).unwrap(),
                    r.inst.unit_for(R1, Some("A")).unwrap(),
                    r.inst.unit_for(R2, None).unwrap(),
                    r.inst.unit_for(R2, Some("B")).unwrap(),
                ];
                let mut want: Option<ResidentUnit> = None;
                for op in ops {
                    match op {
                        0..4 => {
                            r.inst.start_main(units[op].clone()).await.unwrap();
                            want = Some(units[op].clone());
                            up(&r).await;
                        }
                        4 => {
                            r.inst.stop_main().await.unwrap();
                            want = None;
                        }
                        _ => {
                            if let Some(u) = want.clone() {
                                r.inst.restart_main(u).await.unwrap();
                                up(&r).await;
                            }
                        }
                    }
                    let servers = live_with_marker(&r.marker)
                        .into_iter()
                        .filter(|p| !common::runtime_rig::cmdline(p.pid).contains("runtime-guard"))
                        .count();
                    assert_eq!(servers, usize::from(want.is_some()), "{op}");
                    assert_eq!(r.inst.current_unit().await, want);
                }
                r.inst.stop_main().await.unwrap();
                assert!(live_with_marker(&r.marker).is_empty());
            });
            Ok(())
        })
        .unwrap();
}

/// A script's own shell adds these; they are not the runtime env.
const SHELL_ADDED: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

fn recorded_env(r: &Rig) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(r.dir.0.join("llama-server.env")).unwrap();
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| !SHELL_ADDED.contains(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Verifies: REQ-RT-021/AC1
#[tokio::test]
async fn recorded_env_is_allowlist_plus_runtime_plus_profile() {
    let daemon = [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/t"),
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C"),
        ("TZ", "UTC"),
        ("AWS_SECRET_ACCESS_KEY", "never"),
        ("RUST_LOG", "debug"),
        ("CUDA_VISIBLE_DEVICES", "7"),
    ];
    let r = rig_with(&daemon, ", CUDA_VISIBLE_DEVICES = \"0\"", "", true);
    r.inst
        .start_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    up(&r).await;
    let got = recorded_env(&r);
    let mut want: BTreeMap<String, String> = [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/t"),
        ("LANG", "C.UTF-8"),
        ("LC_ALL", "C"),
        ("TZ", "UTC"),
        ("CUDA_VISIBLE_DEVICES", "0"), // runtime.env wins over the daemon's ambient value
        ("GGML_PROFILE_MARK", "a"),    // profile process_env
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    for k in ["FAKE_SCENARIO", "FAKE_RECORD"] {
        want.insert(k.into(), r.cfg.runtimes[R1].env[k].clone());
    }
    assert_eq!(got, want);
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-021/AC2
#[tokio::test]
async fn ambient_llama_arg_does_not_reach_runtime() {
    let daemon = [
        ("PATH", "/usr/bin:/bin"),
        ("LLAMA_ARG_CTX_SIZE", "999"),
        ("GGML_CUDA_FORCE_MMQ", "1"),
        ("MOE_CACHE", "x"),
    ];
    let r = rig_with(&daemon, "", "", true);
    r.inst
        .start_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    up(&r).await;
    // the runtime gets nothing from the real process environment either (cargo sets CARGO_*
    // for every test): its env is cleared, not filtered afterwards
    let got = recorded_env(&r);
    assert!(
        !got.keys()
            .any(|k| k.starts_with("CARGO") || k.starts_with("LLAMA_ARG")),
        "{got:?}"
    );
    let rec = records(&r);
    let env = rec.iter().find(|e| e["kind"] == "env").unwrap()["env"].to_string();
    assert!(!env.contains("LLAMA_ARG_CTX_SIZE"), "{env}");
    assert!(!env.contains("MOE_CACHE"), "{env}");
    assert!(!env.contains("999"), "{env}");
    assert!(
        !env.contains("FORCE_MMQ"),
        "r1 does not configure it: {env}"
    );
    let warns: Vec<String> = r
        .shared
        .recent_logs()
        .into_iter()
        .filter(|l| l.contains("LLAMA_ARG_CTX_SIZE"))
        .collect();
    assert_eq!(warns.len(), 1, "one warning: {warns:?}");
    assert!(!warns[0].contains("999"), "the value is never logged");
    // a second start of the same daemon does not repeat the warning
    r.inst
        .restart_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    let n = r
        .shared
        .recent_logs()
        .iter()
        .filter(|l| l.contains("LLAMA_ARG_CTX_SIZE"))
        .count();
    assert_eq!(n, 1);
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-021/AC1, REQ-RT-021/AC2
#[test]
fn env_build_is_an_allowlist_and_drops_configured_family_vars_only_when_unconfigured() {
    let daemon: Vec<(String, String)> = [
        ("PATH", "/bin"),
        ("LC_TIME", "x"),
        ("LD_LIBRARY_PATH", "/ambient"),
        ("CUDA_HOME", "/ambient"),
        ("GGML_A", "ambient"),
        ("GGML_B", "ambient"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let rt: BTreeMap<String, String> = [("GGML_A".to_string(), "configured".to_string())].into();
    let pe: BTreeMap<String, String> = [("GGML_A".to_string(), "profile".to_string())].into();
    let (e, warns) = env::build(&daemon, &rt, &pe);
    let got: Vec<(&str, &str)> = e
        .vars()
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    // CUDA_* / LD_LIBRARY_PATH come only from configuration; process_env wins over runtime env
    assert_eq!(
        got,
        [("GGML_A", "profile"), ("LC_TIME", "x"), ("PATH", "/bin")]
    );
    assert_eq!(warns.len(), 1);
    assert!(warns[0].contains("GGML_B") && !warns[0].contains("ambient"));
    // hash: over sorted k=v, so insertion order never matters
    let (e2, _) = env::build(&daemon.iter().rev().cloned().collect::<Vec<_>>(), &rt, &pe);
    assert_eq!(e.hash(), e2.hash());
    let pe2: BTreeMap<String, String> = [("GGML_A".to_string(), "other".to_string())].into();
    assert_ne!(e.hash(), env::build(&daemon, &rt, &pe2).0.hash());
}

/// Verifies: REQ-RT-021/AC3, REQ-PROF-009/AC1
#[test]
fn resolved_snapshot_has_env_and_hash() {
    let cfg = parse(&config_text(
        Path::new("/tmp"),
        Path::new("/opt/llama-server"),
        "",
        "",
    ));
    let daemon: Vec<(String, String)> = vec![("PATH".into(), "/bin".into())];
    let (a, _) = resolve_profile(&cfg, &daemon, "A").unwrap();
    assert_eq!(a.runtime, R1);
    assert_eq!(a.model_path, PathBuf::from("/m/a.gguf"));
    assert_eq!(a.args, ["--ctx-size", "4096", "--no-warmup"]);
    assert_eq!(a.env.vars()["GGML_PROFILE_MARK"], "a");
    assert_eq!(a.env.vars()["PATH"], "/bin");
    assert_eq!(a.resolved_hash.len(), 64);
    assert!(a.resolved_hash.chars().all(|c| c.is_ascii_hexdigit()));
    // a model hash that was not measured is None with a reason, never a made-up value
    assert!(a.model_sha256.is_none() && a.model_sha256_note.is_some());
    // the registry's env params are part of the effective env
    let (b, _) = resolve_profile(&cfg, &daemon, "B").unwrap();
    assert_eq!(b.env.vars()["GGML_CUDA_REGISTER_HOST"], "1");
    assert_eq!(b.env.vars()["GGML_CUDA_FORCE_MMQ"], "1");
    // the same inputs give the same hash; another env gives another hash
    assert_eq!(
        resolve_profile(&cfg, &daemon, "A").unwrap().0.resolved_hash,
        a.resolved_hash
    );
    let other: Vec<(String, String)> = vec![("PATH".into(), "/usr/bin".into())];
    assert_ne!(
        resolve_profile(&cfg, &other, "A").unwrap().0.resolved_hash,
        a.resolved_hash
    );
    assert!(resolve_profile(&cfg, &daemon, "nope").is_err());
}

/// Verifies: REQ-RT-007/AC1
#[tokio::test]
async fn the_fingerprint_belongs_to_the_unit_that_ran() {
    let r = rig();
    assert!(r.inst.last_fingerprint().is_none(), "nothing started yet");
    let id = |r: &Rig| {
        r.inst
            .last_fingerprint()
            .and_then(|f| f.runtime_id.value)
            .unwrap_or_default()
    };
    r.inst
        .start_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    assert_eq!(id(&r), R1);
    let first = r.inst.last_fingerprint().unwrap();
    r.inst
        .start_main(r.inst.unit_for(R2, Some("B")).unwrap())
        .await
        .unwrap();
    assert_eq!(
        id(&r),
        R2,
        "a switch to the other runtime changes the fingerprint"
    );
    // The earlier unit's record is untouched by the later start.
    assert_eq!(first.runtime_id.value.as_deref(), Some(R1));
    r.inst.stop_main().await.unwrap();
    assert_eq!(
        id(&r),
        R2,
        "after the stop, the dump still describes the unit that ran"
    );
}

/// Verifies: REQ-PROF-009/AC1
///
/// A build that was not probed is said to be unknown, with the reason, never left out.
#[test]
fn an_unprobed_build_is_null_with_a_reason_in_the_resolved_profile() {
    let text = "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/x\"\n\
                [profiles.A]\nruntime = \"r\"\nmodel = \"/m.gguf\"\n";
    let cfg =
        lazyllama::config::parse_v2(text, std::path::Path::new("/c.toml"), &|_| None).unwrap();
    let (r, _) = resolve_profile(&cfg, &[], "A").unwrap();
    for part in [r.fingerprint.commit, r.fingerprint.server_sha256] {
        assert_eq!(part.value, None);
        assert!(!part.source.is_empty());
    }
}
