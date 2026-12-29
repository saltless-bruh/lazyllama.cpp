#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.9: profile validation against the probed capabilities, and the availability of profiles
//! in `/v1/models` and `/v1/status`. The start-path tests drive the real `Instances` and guard
//! against `fake-llama-server`; the HTTP tests drive the real control API.
mod common;

use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::{fake_bin, start_managed};
use fake_llama_server::Scenario;
use lazyllama::config::{Profile, parse_v2};
use lazyllama::control_api::{ControlApi, ProfileMeta, serve};
use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
use lazyllama::runtime::backend::{Backend, StartError};
use lazyllama::runtime::board::CapabilityBoard;
use lazyllama::runtime::capability::{CapabilitySet, from_help};
use lazyllama::runtime::instances::{Instances, MainCfg};
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::process::Spawner;
use lazyllama::runtime::resolved::resolve_args_with;
use lazyllama::runtime::validate::{self, ServeMode, runtime_settings};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/runtimes");

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{rel}")).unwrap()
}

/// The capabilities of the captured upstream build (help and version of `8cef8201a`).
fn upstream_caps() -> CapabilitySet {
    from_help(
        &fixture("upstream/8cef8201a/help.txt"),
        &fixture("upstream/8cef8201a/version.txt"),
    )
}

fn profile(params: &[(&str, toml::Value)], extra: &[&str]) -> Profile {
    Profile {
        runtime: "rt".into(),
        model: "/m/a.gguf".into(),
        extra_args: extra.iter().map(ToString::to_string).collect(),
        process_env: BTreeMap::new(),
        serve: true,
        description: None,
        tags: vec![],
        est_vram_gb: None,
        est_ram_gb: None,
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect(),
    }
}

fn int(n: i64) -> toml::Value {
    toml::Value::Integer(n)
}

fn text(s: &str) -> toml::Value {
    toml::Value::String(s.into())
}

fn overrides(names: &[&str]) -> BTreeMap<String, bool> {
    names.iter().map(|n| ((*n).to_string(), true)).collect()
}

// ---------------------------------------------------------------- the start path

struct Rig {
    dir: ShortDir,
    inst: Arc<Instances>,
    shared: Arc<Shared>,
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

/// A router runtime (`fake-llama-server` with `help`) and one profile `A` with `profile_toml`.
/// There is no `router_ini`, so the preset is generated from the profile.
fn rig(help: &str, profile_toml: &str) -> Rig {
    let dir = ShortDir::new("rv");
    let server = dir.0.join("llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    std::fs::write(dir.0.join("llama-server.help.txt"), help).unwrap();
    std::fs::write(dir.0.join("llama-server.version.txt"), "version: 1 (abc)\n").unwrap();
    let scen = dir.0.join("scenario.toml");
    std::fs::write(&scen, "[[models]]\nid = \"A\"\nloaded = false\n").unwrap();
    let rec = dir.0.join("record.jsonl");
    std::fs::write(&rec, "").unwrap();
    let text = format!(
        "schema_version = 2\n\n[runtimes.r1]\ntype = \"llama.cpp\"\nserver = {s}\n\
         env = {{ FAKE_SCENARIO = {sc}, FAKE_RECORD = {rc} }}\n\n\
         [profiles.A]\nruntime = \"r1\"\nmodel = \"/m/a.gguf\"\n{profile_toml}\n",
        s = q(&server),
        sc = q(&scen),
        rc = q(&rec),
    );
    let env = |k: &str| (k == "HOME").then(|| "/home/t".to_string());
    let cfg = parse_v2(&text, Path::new("/cfg/c.toml"), &env).unwrap();
    let key_file = dir.0.join("runtime.key");
    std::fs::write(&key_file, "k").unwrap();
    let spawner = Spawner::start().unwrap();
    let real = LlamaCpp::new(
        "r1",
        server,
        PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
        spawner,
        200,
    )
    .unwrap();
    let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
    backends.insert("r1".into(), Arc::new(real));
    let shared = Shared::new(
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 4,
            ram_total_gb: 8.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        },
        RuntimeModeName::Managed,
    );
    let inst = Instances::new(
        cfg,
        backends,
        vec![("PATH".into(), "/usr/bin:/bin".into())],
        MainCfg {
            port: free_port(),
            router_ini: None,
            state_dir: dir.0.join("state"),
            key_file,
            api_key: "k".into(),
        },
        shared.clone(),
    )
    .unwrap();
    Rig { dir, inst, shared }
}

fn records(r: &Rig) -> Vec<Value> {
    std::fs::read_to_string(r.dir.0.join("record.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn argv_lines(r: &Rig) -> usize {
    records(r).iter().filter(|e| e["kind"] == "argv").count()
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
#[tokio::test]
async fn unsupported_param_refused_before_spawn() {
    // The upstream build has no `moe_cache` and no `mtp` capability; `ctx_size` is fine.
    let r = rig(
        &fixture("upstream/8cef8201a/help.txt"),
        "ctx_size = 4096\nmoe_cache_capacity = 8\nspec_type = \"mtp\"\n",
    );
    let unit = r.inst.unit_for("r1", Some("A")).unwrap();
    let err = r.inst.start_main(unit).await.unwrap_err();
    let StartError::Capability(e) = &err else {
        panic!("not a capability error: {err}");
    };
    assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING");
    assert_eq!(e.params, ["moe_cache_capacity", "spec_type"], "{err}");
    assert!(err.to_string().starts_with("RUNTIME_CAPABILITY_MISSING"));
    // no process was started: the fake writes an `argv` line first thing when it runs
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(argv_lines(&r), 0, "{:?}", records(&r));
    assert!(r.inst.main_health().await.is_none());
}

/// Verifies: REQ-RT-008/AC1
#[tokio::test]
async fn a_supported_profile_starts_and_reaches_the_runtime() {
    let r = rig(&fixture("fake-a/help.txt"), "ctx_size = 4096\n");
    let unit = r.inst.unit_for("r1", Some("A")).unwrap();
    r.inst.start_main(unit).await.unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while argv_lines(&r) == 0 {
        assert!(Instant::now() < end, "the runtime never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    r.inst.stop_main().await.unwrap();
}

// ---------------------------------------------------------------- validate::profile

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
#[test]
fn a_typed_param_whose_capability_is_absent_is_listed() {
    let caps = upstream_caps(); // no mtp, moe_cache_profile or async_cpu_split in this build
    let p = profile(
        &[
            ("spec_type", text("mtp")),
            ("moe_cache_profile", text("/p.json")),
            ("async_cpu", toml::Value::Boolean(false)),
            ("ctx_size", int(4096)),
        ],
        &[],
    );
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING");
    assert_eq!(e.params, ["async_cpu", "moe_cache_profile", "spec_type"]);
    assert_eq!(e.params.len(), e.reasons.len());
    assert!(e.reasons.iter().any(|r| r.contains("mtp")), "{e}");
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn a_typed_param_without_a_capability_needs_its_flag_in_the_help() {
    // CR-16: every typed param is checked against the help flag set. `--rope-freq-base` has no
    // capability and the fake's help does not list it; `--ctx-size` is listed.
    let caps = from_help(&fixture("fake-a/help.txt"), "version: 1 (abc)\n");
    let p = profile(&[("rope_freq_base", toml::Value::Float(1e6))], &[]);
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING");
    assert_eq!(e.params, ["rope_freq_base"], "{e}");
    assert!(e.reasons[0].contains("not listed"), "{e}");
    let ok = profile(&[("ctx_size", int(4096))], &[]);
    assert!(validate::profile(&ok, &caps, ServeMode::Single).is_ok());
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn a_typed_param_whose_flag_the_help_lists_as_removed_is_refused() {
    let removed = from_help(
        "--rope-freq-base N   the argument has been removed.\n  -c, --ctx-size N  c\n",
        "version: 1 (abc)\n",
    );
    let p = profile(&[("rope_freq_base", toml::Value::Float(1e6))], &[]);
    let e = validate::profile(&p, &removed, ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["rope_freq_base"], "{e}");
    assert!(e.reasons[0].contains("removed"), "{e}");
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn a_router_preset_key_is_allowed_in_router_mode_only() {
    // `stop-timeout` is exclusive to presets (upstream README, "Model presets"): the help
    // cannot list it, and the operator's own router.ini sets it (migrated to `extra_args`).
    let caps = upstream_caps();
    let p = profile(&[], &["--stop-timeout", "300"]);
    assert!(validate::profile(&p, &caps, ServeMode::Router).is_ok());
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["--stop-timeout"], "{e}");
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
#[test]
fn an_extra_args_flag_must_be_in_the_help_and_a_removed_one_is_unsupported() {
    let caps = upstream_caps();
    let p = profile(
        &[],
        &[
            "--no-warmup",
            "--made-up-flag",
            "--spec-ngram-size-n",
            "5",
            "--spec-ngram-size-m=6",
        ],
    );
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(
        e.params,
        [
            "--spec-ngram-size-m",
            "--spec-ngram-size-n",
            // a flag that the help does not list is named by its place
            "extra_args entry 2"
        ],
        "{e}"
    );
    let removed = e.reasons.iter().filter(|r| r.contains("removed")).count();
    assert_eq!(removed, 2, "{e}");
    // an argument value is never echoed
    assert!(!e.to_string().contains("=6"), "{e}");
    assert!(
        !e.reasons
            .iter()
            .any(|r| r.split_whitespace().any(|w| w == "5")),
        "{e}"
    );
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn capabilities_set_only_by_overrides_make_their_params_valid() {
    let mut caps = upstream_caps();
    let wanted = [
        "mtp",
        "moe_cache_profile",
        "async_cpu_split",
        "moe_cache",
        "turboquant_kv",
    ];
    let p = profile(
        &[
            ("spec_type", text("draft-mtp")),
            ("moe_cache_profile", text("/p.json")),
            ("async_cpu", toml::Value::Boolean(false)),
        ],
        &[],
    );
    assert!(validate::profile(&p, &caps, ServeMode::Single).is_err());
    caps.apply_overrides(&overrides(&wanted)).unwrap();
    let a = validate::profile(&p, &caps, ServeMode::Single).unwrap();
    for flag in ["--spec-type", "--moe-cache-profile", "--no-sched-async-cpu"] {
        assert!(a.args.iter().any(|x| x == flag), "{flag} in {:?}", a.args);
    }
    // an override of `false` takes the capability away again
    let mut off = caps.clone();
    off.apply_overrides(&BTreeMap::from([("mtp".to_string(), false)]))
        .unwrap();
    let e = validate::profile(&p, &off, ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["spec_type"]);
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn the_async_cpu_off_switch_in_extra_args_keeps_validating() {
    let mut caps = upstream_caps();
    caps.apply_overrides(&overrides(&["async_cpu_split"]))
        .unwrap();
    // The off switch of an optimization is how a baseline turns a default-on feature off.
    let p = profile(&[], &["--no-sched-async-cpu"]);
    assert!(validate::profile(&p, &caps, ServeMode::Router).is_ok());
    // without the capability the switch is not accepted
    let e = validate::profile(&p, &upstream_caps(), ServeMode::Router).unwrap_err();
    assert_eq!(e.params, ["--no-sched-async-cpu"], "{e}");
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn every_registry_flag_without_a_capability_is_listed_by_the_captured_upstream_help() {
    use lazyllama::model::params::{FlagSpec, Kind, PARAMS};
    let caps = upstream_caps();
    for spec in PARAMS
        .iter()
        .filter(|s| s.capability.is_none() && matches!(s.flag, FlagSpec::Flag(_)))
    {
        let value = match spec.kind {
            Kind::Int { min, .. } => int(min.max(1)),
            Kind::Float => toml::Value::Float(1.5),
            Kind::Bool => toml::Value::Boolean(true),
            // a listed value where the help gives a list: another one is refused
            Kind::Enum | Kind::Path => match spec.flag {
                FlagSpec::Flag(f) => text(
                    caps.choices(f)
                        .and_then(|v| v.first())
                        .map_or("x", String::as_str),
                ),
                _ => text("x"),
            },
            Kind::List => toml::Value::Array(vec![text("x")]),
        };
        let p = profile(&[(spec.name, value)], &[]);
        let r = validate::profile(&p, &caps, ServeMode::Single);
        assert!(r.is_ok(), "{}: {:?}", spec.name, r.err());
    }
}

/// Verifies: REQ-RT-008/AC1
#[test]
fn a_variant_param_with_its_capability_overridden_is_not_a_missing_capability() {
    // `moe_cache_capacity` picks its flag from the capability's variant (an override names none).
    // An override says the capability is there; the param is then not a capability error.
    let p = profile(&[("moe_cache_capacity", int(8))], &[]);
    let e = validate::profile(&p, &upstream_caps(), ServeMode::Single).unwrap_err();
    assert!(e.reasons[0].contains("moe_cache capability"), "{e}");
    let mut caps = upstream_caps();
    caps.apply_overrides(&overrides(&["moe_cache"])).unwrap();
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert!(!e.reasons[0].contains("does not have"), "{e}");
}

/// Verifies: REQ-RT-008/AC2
#[test]
fn a_secret_value_in_extra_args_is_never_echoed() {
    // `-s3cretvalue` starts with a dash and is not a number, so it looks like a flag; it is the
    // value of `--hf-token` (a secret-bearing key, T4.6's predicate), so it is not read as one.
    let caps = upstream_caps();
    let p = profile(&[], &["--hf-token", "-s3cretvalue", "--made-up-flag"]);
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["extra_args entry 3"], "{e}");
    assert!(!format!("{e:?}").contains("s3cretvalue"), "{e:?}");
}

/// Verifies: REQ-RT-008/AC2
#[test]
fn a_value_that_cannot_be_written_is_not_echoed() {
    let caps = upstream_caps();
    let bad = toml::Value::Array(vec![text("s3cretvalue")]);
    let p = profile(&[("ctx_size", bad)], &[]);
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["ctx_size"], "{e}");
    assert!(!format!("{e:?}").contains("s3cretvalue"), "{e:?}");
}

/// Verifies: REQ-RT-008/AC2
#[test]
fn a_resolve_failure_that_is_not_a_capability_has_its_own_code_and_names_the_param() {
    let caps = upstream_caps();
    let bad = toml::Value::Array(vec![text("x")]);
    let p = profile(&[("ctx_size", bad)], &[]);
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.code, "CONFIG_INVALID", "{e}");
    assert_eq!(e.params, ["ctx_size"]);
    // an unresolved variant is still a capability error, and names the param
    let mut caps = upstream_caps();
    caps.apply_overrides(&overrides(&["moe_cache"])).unwrap();
    let p = profile(&[("moe_cache_capacity", int(8))], &[]);
    let e = validate::profile(&p, &caps, ServeMode::Single).unwrap_err();
    assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING", "{e}");
    assert_eq!(e.params, ["moe_cache_capacity"]);
}

/// Verifies: REQ-RT-008/AC3
#[test]
fn sampler_param_rejected_in_router_mode() {
    let caps = upstream_caps();
    let p = profile(&[("ctx_size", int(4096))], &["--temp", "0.7", "--top-k=40"]);
    let e = validate::profile(&p, &caps, ServeMode::Router).unwrap_err();
    assert_eq!(e.params, ["--temp", "--top-k"], "{e}");
    assert!(
        e.reasons
            .iter()
            .all(|r| r.contains("router presets ignore sampler settings")),
        "{e}"
    );
    // a single-model server takes them on its command line
    let a = validate::profile(&p, &caps, ServeMode::Single).unwrap();
    assert!(a.args.iter().any(|x| x == "--temp"));
}

// ---------------------------------------------------------------- availability over HTTP

fn gguf(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn meta(model: &Path, server: &Path, serve: bool) -> ProfileMeta {
    ProfileMeta {
        model: model.display().to_string(),
        offload: false,
        est_vram_gb: Some(0.1),
        est_ram_gb: Some(0.1),
        serve,
        server: Some(server.to_path_buf()),
        files_authoritative: true,
        runtime: None,
        profile: None,
    }
}

struct Api {
    base: String,
    _fake: fake_llama_server::Handle,
    _dir: tempfile::TempDir,
}

/// The control API over `profiles`; the upstream router lists `A` and a preset named `default`.
async fn api(profiles: impl FnOnce(&Path, &Path) -> HashMap<String, ProfileMeta>) -> Api {
    api_with(CapabilityBoard::default(), profiles).await
}

async fn api_with(
    board: CapabilityBoard,
    profiles: impl FnOnce(&Path, &Path) -> HashMap<String, ProfileMeta>,
) -> Api {
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("llama-server");
    std::fs::write(&server, "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut s = Scenario::default();
    for id in ["A", "default"] {
        s.models.push(fake_llama_server::ModelSpec {
            id: id.into(),
            loaded: true,
            never_loads: false,
        });
    }
    let fake = fake_llama_server::spawn(s).await;
    let (tx, rx) = mpsc::channel(64);
    std::mem::forget(rx); // the event channel stays open for the test
    let api = Arc::new(
        ControlApi::new(
            profiles(dir.path(), &server),
            fake.base_url(),
            None,
            None,
            0.0,
            0.0,
            tx,
        )
        .unwrap()
        .capability_board(board),
    );
    let port = free_port();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    tokio::spawn(serve(api, addr));
    let base = format!("http://{addr}");
    for _ in 0..100 {
        if reqwest::get(format!("{base}/healthz")).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Api {
        base,
        _fake: fake,
        _dir: dir,
    }
}

async fn get(a: &Api, path: &str) -> Value {
    reqwest::get(format!("{}{path}", a.base))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn ids(models: &Value) -> Vec<String> {
    models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect()
}

/// Verifies: REQ-PRX-014/AC1
#[tokio::test]
async fn models_lists_served_available_profiles() {
    let a = api(|d, srv| {
        HashMap::from([
            (
                "A".to_string(),
                meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true),
            ),
            (
                "B".to_string(),
                meta(&gguf(d, "b.gguf", b"GGUF.."), srv, true),
            ),
        ])
    })
    .await;
    let v = get(&a, "/v1/models").await;
    assert_eq!(v["object"], "list");
    let mut data = v["data"].as_array().unwrap().clone();
    data.sort_by_key(|m| m["id"].as_str().unwrap().to_string());
    assert_eq!(
        data,
        [
            json!({"id":"A","object":"model","owned_by":"lazyllama"}),
            json!({"id":"B","object":"model","owned_by":"lazyllama"})
        ]
    );
}

/// Verifies: REQ-PRX-014/AC2, REQ-PROF-010/AC1, REQ-PRX-015/AC2
#[tokio::test]
async fn missing_model_absent_from_models_and_listed_unavailable() {
    let a = api(|d, srv| {
        HashMap::from([
            (
                "A".to_string(),
                meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true),
            ),
            ("gone".to_string(), meta(&d.join("gone.gguf"), srv, true)),
            (
                "junk".to_string(),
                meta(&gguf(d, "j.gguf", b"NOPE.."), srv, true),
            ),
            (
                "norun".to_string(),
                meta(
                    &gguf(d, "n.gguf", b"GGUF.."),
                    &d.join("no-such-server"),
                    true,
                ),
            ),
        ])
    })
    .await;
    assert_eq!(ids(&get(&a, "/v1/models").await), ["A"]);
    let st = get(&a, "/v1/status").await;
    let mut un: Vec<(String, String, String)> = st["unavailable"]
        .as_array()
        .unwrap_or_else(|| panic!("no unavailable list: {st}"))
        .iter()
        .map(|u| {
            (
                u["id"].as_str().unwrap().into(),
                u["code"].as_str().unwrap().into(),
                u["reason"].as_str().unwrap().into(),
            )
        })
        .collect();
    un.sort();
    let codes: Vec<(&str, &str)> = un
        .iter()
        .map(|(i, c, _)| (i.as_str(), c.as_str()))
        .collect();
    assert_eq!(
        codes,
        [
            ("gone", "MODEL_NOT_FOUND"),
            ("junk", "MODEL_NOT_FOUND"),
            ("norun", "RUNTIME_NOT_FOUND")
        ]
    );
    assert!(un.iter().all(|(_, _, reason)| !reason.is_empty()));
    assert!(un[1].2.contains("GGUF"), "{}", un[1].2);
}

/// Verifies: REQ-PRX-015/AC2
#[tokio::test]
async fn status_unavailable_is_an_empty_list_when_everything_is_available() {
    let a = api(|d, srv| {
        HashMap::from([(
            "A".to_string(),
            meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true),
        )])
    })
    .await;
    let st = get(&a, "/v1/status").await;
    assert_eq!(st["unavailable"], json!([]), "{st}");
}

/// Verifies: REQ-PRX-014/AC3
#[tokio::test]
async fn phantom_default_not_listed() {
    // The upstream router itself lists `default`; it is not a profile.
    let a = api(|d, srv| {
        HashMap::from([(
            "A".to_string(),
            meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true),
        )])
    })
    .await;
    let up: Value = reqwest::get(format!("{}/v1/models", a._fake.base_url()))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ids(&up).contains(&"default".to_string()), "{up}");
    let ours = get(&a, "/v1/models").await;
    assert_eq!(ids(&ours), ["A"], "{ours}");
}

/// Verifies: REQ-PROF-007/AC1, REQ-PRX-014/AC2
#[tokio::test]
async fn serve_false_is_404_model_not_found() {
    let a = api(|d, srv| {
        HashMap::from([
            (
                "A".to_string(),
                meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true),
            ),
            (
                "hidden".to_string(),
                meta(&gguf(d, "h.gguf", b"GGUF.."), srv, false),
            ),
        ])
    })
    .await;
    assert_eq!(ids(&get(&a, "/v1/models").await), ["A"]);
    let r = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", a.base))
        .header("content-type", "application/json")
        .body(r#"{"model":"hidden","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["code"], "MODEL_NOT_FOUND", "{body}");
    // not served is not unavailable
    let st = get(&a, "/v1/status").await;
    assert_eq!(st["unavailable"], json!([]), "{st}");
}

/// Verifies: REQ-PROF-007/AC1
#[tokio::test]
async fn serve_false_is_404_on_the_ensure_routes_too() {
    let a = api(|d, srv| {
        HashMap::from([(
            "hidden".to_string(),
            meta(&gguf(d, "h.gguf", b"GGUF.."), srv, false),
        )])
    })
    .await;
    let c = reqwest::Client::new();
    let r = c
        .post(format!("{}/v1/ensure", a.base))
        .json(&json!({"profile": "hidden"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["code"], "MODEL_NOT_FOUND", "{body}");
    let r = c
        .get(format!("{}/v1/ensure/stream?profile=hidden", a.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["code"], "MODEL_NOT_FOUND", "{body}");
}

/// Verifies: REQ-RT-008/AC2, REQ-PRX-014/AC2, REQ-PRX-015/AC2
#[tokio::test]
async fn a_profile_that_fails_validation_is_unavailable_with_the_capability_code() {
    let board = CapabilityBoard::default();
    board.publish("rt", upstream_caps()); // no `mtp` in this build
    let a = api_with(board, |d, srv| {
        let mut bad = meta(&gguf(d, "a.gguf", b"GGUF.."), srv, true);
        bad.profile = Some(profile(&[("spec_type", text("mtp"))], &[]));
        let mut good = meta(&gguf(d, "b.gguf", b"GGUF.."), srv, true);
        good.profile = Some(profile(&[("ctx_size", int(4096))], &[]));
        // a runtime that was never probed is not judged
        let mut unprobed = meta(&gguf(d, "c.gguf", b"GGUF.."), srv, true);
        let mut p = profile(&[("spec_type", text("mtp"))], &[]);
        p.runtime = "other".into();
        unprobed.profile = Some(p);
        HashMap::from([
            ("bad".to_string(), bad),
            ("good".to_string(), good),
            ("unprobed".to_string(), unprobed),
        ])
    })
    .await;
    let mut listed = ids(&get(&a, "/v1/models").await);
    listed.sort();
    assert_eq!(listed, ["good", "unprobed"]);
    let st = get(&a, "/v1/status").await;
    assert_eq!(st["unavailable"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["unavailable"][0]["id"], "bad", "{st}");
    assert_eq!(
        st["unavailable"][0]["code"], "RUNTIME_CAPABILITY_MISSING",
        "{st}"
    );
    let why = st["unavailable"][0]["reason"].as_str().unwrap();
    assert!(why.contains("spec_type") && why.contains("mtp"), "{why}");
}

// ---------------------------------------------------------------- the daemon

/// Verifies: REQ-CFG-006/AC2, REQ-PROF-010/AC1, REQ-PRX-014/AC2
///
/// REQ-PROF-010/AC1 (r2.11, CR-17): a managed daemon owns its model files and judges them, also
/// when it reads the operator's v1 `router_ini` (the managed rig has `llama_server` and
/// `router_ini`; its profile `A` names `a.gguf`, which does not exist).
#[tokio::test]
async fn a_managed_daemon_with_a_missing_model_starts_and_reports_it() {
    let m = start_managed("", &[]);
    assert_eq!(
        m.d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        m.d.log()
    );
    let st: Value = reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["unavailable"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["unavailable"][0]["id"], "A", "{st}");
    assert_eq!(st["unavailable"][0]["code"], "MODEL_NOT_FOUND", "{st}");
    let models: Value = reqwest::get(m.d.url("/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ids(&models), Vec::<String>::new(), "{models}");
}

/// Verifies: REQ-PROF-010/AC1, REQ-PRX-014/AC1
///
/// REQ-PROF-010/AC1 (r2.11, CR-17): in external mode (no managed runtime: `llama_server`
/// unset) model files are not judged, so the profiles of a v1 config stay listed.
#[tokio::test]
async fn in_external_mode_the_profile_files_are_not_judged() {
    let d = common::DaemonProc::start_setsid(
        "[profiles.A]\nmodel = \"/nowhere/a.gguf\"\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n",
    );
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let st: Value = reqwest::get(d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["unavailable"], json!([]), "{st}");
    let models: Value = reqwest::get(d.url("/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ids(&models), ["A"], "{models}");
}

/// Verifies: REQ-PROF-007/AC1, REQ-PRX-014/AC1, REQ-CFG-011/AC1
#[tokio::test]
async fn a_reload_that_flips_serve_or_the_model_path_changes_models_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("llama-server");
    std::fs::write(&server, "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let model = gguf(dir.path(), "a.gguf", b"GGUF..");
    let (port, upstream) = (free_port(), free_port());
    let cfg = |serve: bool, model: &Path| {
        format!(
            "schema_version = 2\n[daemon]\nport = {port}\nservice_name = \"lazyllama-test-none\"\n\
             [upstream]\nport = {upstream}\n[security]\nrequire_auth = false\n\
             [runtimes.r]\ntype = \"llama.cpp\"\nserver = {}\n\
             [profiles.A]\nruntime = \"r\"\nmodel = {}\nserve = {serve}\n",
            q(&server),
            q(model)
        )
    };
    let d = common::DaemonProc::start_config(port, &cfg(true, &model), &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let models = || async {
        let v: Value = reqwest::get(d.url("/v1/models"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        ids(&v)
    };
    assert_eq!(models().await, ["A"]);
    let token = std::fs::read_to_string(d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let reload = || async {
        let r = reqwest::Client::new()
            .post(d.url("/admin/config/reload"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{}", d.log());
    };
    std::fs::write(d.config_path(), cfg(false, &model)).unwrap();
    reload().await;
    assert!(
        models().await.is_empty(),
        "serve = false must apply on reload"
    );
    std::fs::write(d.config_path(), cfg(true, &model)).unwrap();
    reload().await;
    assert_eq!(models().await, ["A"]);
    let gone = dir.path().join("gone.gguf");
    std::fs::write(d.config_path(), cfg(true, &gone)).unwrap();
    reload().await;
    assert!(
        models().await.is_empty(),
        "a model path that is missing is unavailable"
    );
    let st: Value = reqwest::get(d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["unavailable"][0]["code"], "MODEL_NOT_FOUND", "{st}");
}

// ---------------------------------------------------------------- preset globals (I-4)

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2, REQ-RT-008/AC3
#[test]
fn preset_global_keys_are_judged_as_flags() {
    let caps = upstream_caps();
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("llama-server");
    let globals = "{ moe-cache-slots = \"8\", treads = \"4\", temp = \"0.7\", \
                   LLAMA_ARG_TOP_K = \"3\", ngl = \"99\", stop-timeout = \"5\", \
                   LLAMA_ARG_CACHE_REUSE = \"256\", no-mmap = \"true\" }";
    let text = format!(
        "schema_version = 2\n\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = {}\n\
         preset_globals = {globals}\n",
        q(&server)
    );
    let cfg = parse_v2(&text, Path::new("/cfg/c.toml"), &|_| None).unwrap();
    let def = cfg.runtimes.get("r");
    let e = validate::runtime_settings(def, BTreeMap::new(), &caps, ServeMode::Router).unwrap_err();
    assert_eq!(
        e.params,
        [
            "preset_globals.LLAMA_ARG_TOP_K",
            "preset_globals.moe-cache-slots",
            "preset_globals.temp",
            "preset_globals.treads",
        ],
        "{e}"
    );
    assert!(e.to_string().contains("sampler settings"), "{e}");
    // no preset is written for a single-model server: the globals reach nothing
    validate::runtime_settings(def, BTreeMap::new(), &caps, ServeMode::Single).unwrap();
}

/// Verifies: REQ-RT-008/AC2
#[tokio::test]
async fn an_unsupported_preset_global_stops_the_start_and_is_not_written() {
    let r = rig(&fixture("upstream/8cef8201a/help.txt"), "ctx_size = 4096\n");
    let mut cfg = (*r.inst.config()).clone();
    let globals = &mut cfg.runtimes.get_mut("r1").unwrap().preset_globals;
    globals.insert("moe-cache-slots".into(), "8".into());
    r.inst.set_config(Arc::new(cfg));
    let unit = r.inst.unit_for("r1", Some("A")).unwrap();
    let err = r.inst.start_main(unit).await.unwrap_err();
    assert!(err.to_string().contains("moe-cache-slots"), "{err}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(argv_lines(&r), 0, "{:?}", records(&r));
    assert!(!r.dir.0.join("state").exists(), "a preset was written");
}

// ---------------------------------------------------------------- credential flags

/// A credential flag with what looks like a flag after it, which may hold a secret.
const HIDDEN: [&[&str]; 3] = [
    &["--hf-token", "--n-cpu-ffn=4"],
    &["--api-key", "--totally-unknown-s3cret"],
    &["--hf-token", "--temp=0.1"],
];

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
///
/// It cannot be told whether the next token is the value, so neither reading is taken. The
/// message names the credential flag and never the next token.
#[test]
fn a_flag_after_a_credential_flag_is_refused_in_both_modes() {
    for extra in HIDDEN {
        for mode in [ServeMode::Router, ServeMode::Single] {
            let e = validate::profile(&profile(&[], extra), &upstream_caps(), mode).unwrap_err();
            assert_eq!(e.params, [extra[0]], "{extra:?}: {e}");
            assert_eq!(e.code, "CONFIG_INVALID", "{e}");
            let said = format!("{e} {e:?}");
            assert!(said.contains("its own API key"), "{said}");
            for hidden in ["n-cpu-ffn", "s3cret", "--temp"] {
                assert!(!said.contains(hidden), "{said}");
            }
        }
    }
    // an inline value, or a value that cannot be a flag, is not ambiguous
    for extra in [
        &["--hf-token=-s3cret", "--no-warmup"][..],
        &["--hf-token", "abc", "--no-warmup"],
        &["--image-max-tokens", "-1"],
    ] {
        validate::profile(&profile(&[], extra), &upstream_caps(), ServeMode::Single)
            .unwrap_or_else(|e| panic!("{extra:?}: {e}"));
    }
}

/// Verifies: REQ-RT-008/AC2
#[tokio::test]
async fn a_start_with_a_flag_after_a_credential_flag_spawns_nothing() {
    let help = fixture("upstream/8cef8201a/help.txt");
    let single: Vec<&str> = help.lines().filter(|l| !l.contains("--models-")).collect();
    for help in [help.clone(), single.join("\n")] {
        let r = rig(&help, "");
        // past the loader, which refuses the literal (REQ-SEC-003/AC3): the start refuses too
        let mut cfg = (*r.inst.config()).clone();
        let extra = ["--hf-token", "--n-cpu-ffn=4"].map(String::from);
        cfg.profiles.get_mut("A").unwrap().extra_args = extra.into();
        r.inst.set_config(Arc::new(cfg));
        let unit = r.inst.unit_for("r1", Some("A")).unwrap();
        let e = r.inst.start_main(unit).await.unwrap_err().to_string();
        assert!(e.contains("--hf-token"), "{e}");
        assert!(!e.contains("n-cpu-ffn"), "{e}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(argv_lines(&r), 0, "{:?}", records(&r));
    }
}

/// Verifies: REQ-RT-021/AC2
///
/// A `LLAMA_ARG_*` name that the help lists for no option is passed on, with one warning at each
/// start that names it and the runtime, never its value (INV-03).
#[tokio::test]
async fn an_env_name_that_the_help_does_not_list_is_warned_at_each_start() {
    let r = rig(
        &fixture("upstream/8cef8201a/help.txt"),
        "process_env = { LLAMA_ARG_NO_SUCH_OPTION = \"s3cretvalue\", LLAMA_ARG_CTX_SIZE = \"64\", GGML_MARK = \"1\" }\n",
    );
    let unit = r.inst.unit_for("r1", Some("A")).unwrap();
    for _ in 0..2 {
        r.inst.start_main(unit.clone()).await.unwrap();
        r.inst.stop_main().await.unwrap();
    }
    let logs = r.shared.recent_logs();
    let said: Vec<&String> = logs
        .iter()
        .filter(|l| l.contains("is not listed by the help"))
        .collect();
    assert_eq!(said.len(), 2, "{logs:?}");
    for line in said {
        assert!(line.contains("LLAMA_ARG_NO_SUCH_OPTION"), "{line}");
        assert!(line.contains("\"r1\""), "{line}");
        assert!(!line.contains("s3cretvalue"), "{line}");
    }
}

/// Verifies: REQ-RT-008/AC2
///
/// A variable that the help names for an option takes what the option takes, from a profile's
/// `process_env` and from the runtime's `env` alike.
#[test]
fn an_env_value_is_judged_like_the_flag_of_its_option() {
    let caps = upstream_caps();
    let judged = |name: &str, value: &str, of_runtime: bool| {
        let env = BTreeMap::from([(name.to_string(), value.to_string())]);
        let text = "schema_version = 2\n[runtimes.r1]\ntype = \"llama.cpp\"\nserver = \"/s\"\n";
        let env_of = |k: &str| (k == "HOME").then(|| "/home/t".to_string());
        let cfg = parse_v2(text, Path::new("/cfg/c.toml"), &env_of).unwrap();
        let mut def = cfg.runtimes["r1"].clone();
        let process_env = if of_runtime {
            def.env = env;
            BTreeMap::new()
        } else {
            env
        };
        runtime_settings(Some(&def), process_env, &caps, ServeMode::Single)
    };
    for of_runtime in [false, true] {
        let why = judged("LLAMA_ARG_FLASH_ATTN", "sometimes", of_runtime)
            .unwrap_err()
            .to_string();
        assert!(why.contains("LLAMA_ARG_FLASH_ATTN"), "{why}");
        assert!(why.contains("on, off, auto"), "{why}");
        assert!(!why.contains("sometimes"), "{why}");
        for taken in ["on", "0", "true"] {
            judged("LLAMA_ARG_FLASH_ATTN", taken, of_runtime).unwrap();
        }
    }
    // not a name the help gives to any option, and no `LLAMA_ARG_` name: neither is judged
    judged("LLAMA_ARG_NO_SUCH_OPTION", "sometimes", false).unwrap();
    judged("flash-attn", "sometimes", false).unwrap();
}

// ───────────────────── a refused entry is never echoed ─────────────────────

const HIDDEN_VALUE: &str = "Zq9VALUE";

/// Verifies: REQ-RT-008/AC2, REQ-SEC-006/AC1
///
/// The name of a flag is said only when the help lists it; else the entry's place, and the
/// listed flag that is close.
#[test]
fn a_refused_entry_is_named_by_its_place_and_never_echoed() {
    for (extra, at, near) in [
        (&["--hf-tokn:#"][..], 1, "--hf-token"),
        (&["--verbose", "--no-warmpu\"#"][..], 2, "--no-warmup"),
        (&["-zz#"][..], 1, ""),
        (&["--no-mmapp=#"][..], 1, "--no-mmap"),
        (&["--zzqqxxyy:#"][..], 1, ""),
    ] {
        let extra: Vec<String> = extra.iter().map(|e| e.replace('#', HIDDEN_VALUE)).collect();
        let mut p = profile(&[], &[]);
        p.extra_args = extra.clone();
        let e = validate::profile(&p, &upstream_caps(), ServeMode::Single).unwrap_err();
        let said = format!("{e} {e:?}");
        assert!(!said.contains(HIDDEN_VALUE), "{extra:?}: {said}");
        assert_eq!(e.params, [format!("extra_args entry {at}")], "{said}");
        let hint = format!("did you mean `{near}`");
        assert_eq!(said.contains("did you mean"), !near.is_empty(), "{said}");
        assert!(near.is_empty() || said.contains(&hint), "{said}");
    }
    // a listed name with something stuck to it: the name, and nothing of the rest
    let mut p = profile(&[], &[]);
    p.extra_args = vec![format!("--verbose:{HIDDEN_VALUE}")];
    let e = validate::profile(&p, &upstream_caps(), ServeMode::Single).unwrap_err();
    assert_eq!(e.params, ["--verbose"], "{e}");
    assert!(!format!("{e:?}").contains(HIDDEN_VALUE), "{e:?}");
}

/// Verifies: REQ-RT-008/AC2
///
/// The place is that of the refused entry, not of an earlier one that holds its text.
#[test]
fn the_place_of_a_refused_credential_flag_is_its_own() {
    let mut p = profile(&[], &[]);
    p.extra_args = ["--hf-token-file", "/f", "--hf-token", "--x"]
        .map(String::from)
        .into();
    let help = fixture("upstream/8cef8201a/help.txt");
    let help: String = help
        .lines()
        .filter(|l| !l.contains("--hf-token TOKEN"))
        .map(|l| format!("{l}\n"))
        .collect();
    let caps = from_help(&help, "version: 1 (abc)");
    let said = resolve_args_with(&p, &caps).unwrap_err().to_string();
    assert!(said.contains("extra_args entry 3"), "{said}");
}
