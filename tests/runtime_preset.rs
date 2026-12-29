#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.5: preset generation, router hardening and single-model mode, driven through the real
//! runtime guard against `fake-llama-server` (no mocks of our own code).
mod common;

use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::fake_bin;
use lazyllama::config::{ConfigV2, Env, parse_v2};
use lazyllama::daemon::server::{HostFacts, RuntimeModeName, Shared};
use lazyllama::daemon::state::DaemonState;
use lazyllama::proxy::UpstreamState;
use lazyllama::runtime::backend::Backend;
use lazyllama::runtime::instances::{Instances, LoadPath, MainCfg};
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::preset::{self, PresetEntry, PresetError, PresetFormat};
use lazyllama::runtime::process::Spawner;
use lazyllama::runtime::resolved::{ResolvedArgs, resolve_args};
use lazyllama::runtime::router::{HelpFlags, ModelState, UnitState, parse_models, ready_ids};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const KEY: &str = "test-key";
const R1: &str = "r1";
/// Lists `--models-preset`, `--models-max` and `--no-models-autoload`.
const ROUTER_HELP: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/runtimes/fake-a/help.txt"
);

// ---------------------------------------------------------------- preset text

fn parse(text: &str) -> ConfigV2 {
    let env = |k: &str| (k == "HOME").then(|| "/home/t".to_string());
    let e: Env = &env;
    parse_v2(text, Path::new("/cfg/config.toml"), e).unwrap()
}

/// The three tiers of `tests/fixtures/router/known-good.ini`, as TOML profiles.
fn three_profiles() -> ConfigV2 {
    parse(
        "schema_version = 2\n\n\
         [runtimes.r1]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\n\
         [profiles.A_STD]\nruntime = \"r1\"\nmodel = \"/models/a.gguf\"\nctx_size = 65536\n\
         ngl = 99\nflash_attention = \"on\"\nubatch = 1024\n\n\
         [profiles.A_FOCUS]\nruntime = \"r1\"\nmodel = \"/models/a.gguf\"\nctx_size = 262144\n\
         ubatch = 512\ncache_type_k = \"q8_0\"\n\n\
         [profiles.B]\nruntime = \"r1\"\nmodel = \"/models/b.gguf\"\nctx_size = 65536\nngl = 99\n\
         override_tensor = [\".ffn_.*_exps.=CPU\"]\n",
    )
}

fn resolved(cfg: &ConfigV2) -> Vec<(String, PathBuf, ResolvedArgs)> {
    cfg.profiles
        .iter()
        .map(|(id, p)| (id.clone(), p.model.clone(), resolve_args(p).unwrap()))
        .collect()
}

fn entries(r: &[(String, PathBuf, ResolvedArgs)]) -> Vec<PresetEntry<'_>> {
    r.iter()
        .map(|(id, model, args)| PresetEntry { id, model, args })
        .collect()
}

fn golden(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/presets")
            .join(name),
    )
    .unwrap()
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn three_profiles_render_exactly() {
    let cfg = three_profiles();
    let r = resolved(&cfg);
    let text = preset::render(PresetFormat::UPSTREAM_ROUTER, &entries(&r), &[]).unwrap();
    assert_eq!(text, golden("three_profiles.ini"));
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn globals_and_version_lines_follow_the_format() {
    let cfg = three_profiles();
    let r = resolved(&cfg);
    let globals = [
        ("threads".to_string(), "7".to_string()),
        ("flash-attn".to_string(), "on".to_string()),
    ];
    // `[*]` section: the known-good.ini form.
    let with_star = preset::render(PresetFormat::UPSTREAM_ROUTER, &entries(&r), &globals).unwrap();
    assert_eq!(with_star, golden("three_profiles_globals.ini"));
    // A runtime with a version line and no `[*]`: defaults go into each section.
    let fmt = PresetFormat {
        version: Some(1),
        globals_section: false,
    };
    let inline = preset::render(fmt, &entries(&r), &globals).unwrap();
    assert_eq!(inline, golden("three_profiles_versioned_inline.ini"));
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn text_that_would_start_a_new_line_or_section_is_refused() {
    let args = ResolvedArgs::default();
    let model = PathBuf::from("/m/a.gguf");
    let one = |id: &'static str, m: &'static Path, a: &'static ResolvedArgs| {
        preset::render(
            PresetFormat::UPSTREAM_ROUTER,
            &[PresetEntry {
                id,
                model: m,
                args: a,
            }],
            &[],
        )
    };
    let m: &'static Path = Box::leak(model.into_boxed_path());
    let a: &'static ResolvedArgs = Box::leak(Box::new(args));
    assert_eq!(
        one("A]\n[evil", m, a),
        Err(PresetError::BadSection("A]\n[evil".into()))
    );
    let bad_model: &'static Path = Path::new("/m/a.gguf\n[evil]\nmodel = /x");
    assert_eq!(
        one("A", bad_model, a),
        Err(PresetError::BadValue {
            key: "model".into()
        })
    );
    let injected = ResolvedArgs {
        args: vec![],
        preset: vec![("ctx-size\nmodel".into(), "1".into())],
    };
    let injected: &'static ResolvedArgs = Box::leak(Box::new(injected));
    assert!(matches!(one("A", m, injected), Err(PresetError::BadKey(_))));
    let twice = [
        PresetEntry {
            id: "A",
            model: m,
            args: a,
        },
        PresetEntry {
            id: "A",
            model: m,
            args: a,
        },
    ];
    assert_eq!(
        preset::render(PresetFormat::UPSTREAM_ROUTER, &twice, &[]),
        Err(PresetError::DuplicateSection("A".into()))
    );
}

fn one_profile(extra: &str) -> ConfigV2 {
    parse(&format!(
        "schema_version = 2\n\n[runtimes.r1]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\n\
         [profiles.X]\nruntime = \"r1\"\nmodel = \"/models/x.gguf\"\nctx_size = 4096\n\
         override_tensor = [\"a=CPU\", \"b=CPU\"]\nextra_args = {extra}\n"
    ))
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn extra_args_and_list_params_reach_the_preset() {
    let cfg =
        one_profile(r#"["--no-warmup", "--seed", "42", "--rope-scale=2", "--grp-attn-n", "-1"]"#);
    let r = resolved(&cfg);
    let text = preset::render(PresetFormat::UPSTREAM_ROUTER, &entries(&r), &[]).unwrap();
    assert_eq!(text, golden("extra_args_and_lists.ini"));
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn a_setting_the_preset_cannot_carry_is_an_error_not_a_silent_drop() {
    // a value with no flag before it
    let cfg = one_profile(r#"["--seed", "1", "stray"]"#);
    let p = &cfg.profiles["X"];
    let e = resolve_args(p).unwrap_err();
    // by its place, never by its text: it may be a credential
    let e = e.to_string();
    assert!(e.contains("entry 3") && !e.contains("stray"), "{e}");
    // the same key twice: the router would keep one
    let cfg = one_profile(r#"["--seed", "1", "--seed", "2"]"#);
    let r = resolved(&cfg);
    assert_eq!(
        preset::render(PresetFormat::UPSTREAM_ROUTER, &entries(&r), &[]),
        Err(PresetError::DuplicateKey {
            section: "X".into(),
            key: "seed".into()
        })
    );
}

fn id_strategy() -> impl Strategy<Value = String> {
    "[A-Za-z][A-Za-z0-9_.-]{0,8}"
}

fn kv_strategy() -> impl Strategy<Value = Vec<(String, String)>> {
    proptest::collection::btree_map("[a-z][a-z0-9-]{0,10}", "[ -~]{0,12}", 0..6)
        .prop_map(|m| m.into_iter().filter(|(k, _)| k != "model").collect())
}

proptest! {
    /// Verifies: REQ-RT-018/AC1
    #[test]
    fn render_is_order_independent_and_deterministic(
        sections in proptest::collection::btree_map(id_strategy(), ("[a-z/]{1,10}", kv_strategy()), 1..6),
        globals in kv_strategy(),
        seed in any::<u64>(),
        star in any::<bool>(),
        version in proptest::option::of(0u32..4),
    ) {
        let items: Vec<(String, PathBuf, ResolvedArgs)> = sections
            .iter()
            .map(|(id, (model, kv))| {
                (id.clone(), PathBuf::from(format!("/{model}")), ResolvedArgs { args: vec![], preset: kv.clone() })
            })
            .collect();
        let fmt = PresetFormat { version, globals_section: star };
        let base = preset::render(fmt, &entries(&items), &globals).unwrap();
        // every permutation of the entries gives the same bytes
        let mut shuffled = items.clone();
        let mut s = seed;
        for i in (1..shuffled.len()).rev() {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            shuffled.swap(i, (s >> 33) as usize % (i + 1));
        }
        prop_assert_eq!(&base, &preset::render(fmt, &entries(&shuffled), &globals).unwrap());
        // and the same input twice
        prop_assert_eq!(&base, &preset::render(fmt, &entries(&items), &globals).unwrap());
        // sections come out in sorted order
        let names: Vec<&str> = base
            .lines()
            .filter(|l| l.starts_with('[') && *l != "[*]")
            .map(|l| l.trim_matches(['[', ']']))
            .collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        prop_assert_eq!(names, sorted);
    }
}

/// Verifies: REQ-RT-018/AC2
#[test]
fn write_is_atomic_keeps_one_backup_and_stays_in_the_state_dir() {
    let dir = ShortDir::new("pw");
    let state = dir.0.join("state");
    let hash = "0123456789abcdef";
    let p1 = preset::write(&state, "r1", hash, "first\n").unwrap();
    assert_eq!(p1, state.join("presets/r1-01234567.ini"));
    assert_eq!(std::fs::read_to_string(&p1).unwrap(), "first\n");
    assert!(
        !p1.with_extension("ini.bak").exists(),
        "no old file, no backup"
    );
    let p2 = preset::write(&state, "r1", hash, "second\n").unwrap();
    assert_eq!(p1, p2);
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), "second\n");
    assert_eq!(
        std::fs::read_to_string(state.join("presets/r1-01234567.ini.bak")).unwrap(),
        "first\n"
    );
    let names: Vec<String> = std::fs::read_dir(state.join("presets"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "no temp file is left: {names:?}");
    // a runtime id cannot lead out of the state dir
    for bad in ["../x", "a/b", "", ".hidden"] {
        let e = preset::write(&state, bad, hash, "x").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
    }
    assert!(!dir.0.join("x-01234567.ini").exists());
}

// ------------------------------------------------------------- router status

/// Verifies: REQ-RT-022/AC2
#[test]
fn status_value_maps_to_unit_state() {
    let table = [
        ("unloaded", UnitState::Unloaded),
        ("sleeping", UnitState::Unloaded),
        ("loading", UnitState::Loading),
        ("downloading", UnitState::Loading),
        ("loaded", UnitState::Ready),
        ("failed", UnitState::Failed),
    ];
    for (value, want) in table {
        let object = json!({"id": "A", "status": {"value": value}});
        assert_eq!(ModelState::from_json(&object), Ok(want), "object {value}");
        // the legacy form, a bare string
        let legacy = json!({"id": "A", "status": value});
        assert_eq!(ModelState::from_json(&legacy), Ok(want), "legacy {value}");
    }
    // an unknown value or a missing status is an error, never a guess
    assert!(ModelState::from_json(&json!({"status": {"value": "exploded"}})).is_err());
    assert!(ModelState::from_json(&json!({"status": {}})).is_err());
    assert!(ModelState::from_json(&json!({"id": "A"})).is_err());
    assert!(ModelState::from_json(&json!({"status": 3})).is_err());
}

/// Verifies: REQ-RT-022/AC2
#[test]
fn captured_router_listings_parse_and_a_loaded_entry_is_ready() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/captures");
    let mut seen = 0;
    let mut kinds = std::collections::BTreeSet::new();
    for label in ["baseline", "g1", "g2"] {
        let text = std::fs::read_to_string(root.join(label).join("r0/models.json")).unwrap();
        let mut body: Value = serde_json::from_str(&text).unwrap();
        let models = parse_models(&body);
        assert!(!models.is_empty(), "{label}");
        for m in &models {
            let raw = body["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == m.id.as_str())
                .unwrap()["status"]["value"]
                .as_str()
                .unwrap();
            let want = match raw {
                "loaded" => UnitState::Ready,
                "unloaded" => UnitState::Unloaded,
                other => panic!("{label}/{}: unexpected captured value {other}", m.id),
            };
            assert_eq!(m.state, Ok(want), "{label}/{}", m.id);
            kinds.insert(raw.to_string());
            seen += 1;
        }
        // BD-32: the captured `status.value == "loaded"` entries are the READY ones
        let loaded: Vec<String> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["status"]["value"] == "loaded")
            .map(|e| e["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ready_ids(&body), loaded, "{label}");
        // a capture with one more model the way a loaded router reports it
        let spare = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .position(|e| e["status"]["value"] == "unloaded")
            .unwrap();
        let id = body["data"][spare]["id"].as_str().unwrap().to_string();
        body["data"][spare]["status"]["value"] = json!("loaded");
        assert!(ready_ids(&body).contains(&id), "{label}");
    }
    assert!(
        kinds.contains("loaded") && kinds.contains("unloaded"),
        "{kinds:?}"
    );
    assert!(seen >= 3);
}

/// Verifies: REQ-RT-022/AC2
#[test]
fn help_text_names_the_router_flags() {
    let all = std::fs::read_to_string(ROUTER_HELP).unwrap();
    assert_eq!(
        HelpFlags::from_help(&all),
        HelpFlags {
            native_router: true,
            no_autoload: true
        }
    );
    let none = "  -h, --help   print\n  --alias STRING   set alias\n";
    assert_eq!(
        HelpFlags::from_help(none),
        HelpFlags {
            native_router: false,
            no_autoload: false
        }
    );
    // a flag that only appears inside a longer one is not the flag
    let near = "  --models-preset-dir PATH   x\n  --models-max N   y\n";
    assert!(!HelpFlags::from_help(near).native_router);
}

// ----------------------------------------------------------------- the runtime

struct Rig {
    dir: ShortDir,
    inst: Arc<Instances>,
    shared: Arc<Shared>,
    port: u16,
    state_dir: PathBuf,
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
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

/// A router-mode rig: `help` is the file the fake prints for `--help`, `scenario` its scenario.
fn rig(help: &Path, scenario: &str, router_ini: Option<String>) -> Rig {
    let dir = ShortDir::new("rp");
    let scen = dir.0.join("scenario.toml");
    std::fs::write(&scen, scenario).unwrap();
    let rec = dir.0.join("record.jsonl");
    std::fs::write(&rec, "").unwrap();
    let cfg = parse(&format!(
        "schema_version = 2\n\n\
         [runtimes.{R1}]\ntype = \"llama.cpp\"\nserver = {s}\n\
         env = {{ FAKE_SCENARIO = {scen}, FAKE_RECORD = {rec}, FAKE_HELP_FIXTURE = {help} }}\n\n\
         [profiles.A]\nruntime = \"{R1}\"\nmodel = \"/m/a.gguf\"\nctx_size = 4096\n\n\
         [profiles.B]\nruntime = \"{R1}\"\nmodel = \"/m/b.gguf\"\nngl = 99\n",
        s = q(fake_bin()),
        scen = q(&scen),
        rec = q(&rec),
        help = q(help),
    ));
    let key_file = dir.0.join("runtime.key");
    std::fs::write(&key_file, KEY).unwrap();
    let port = free_port();
    let shared = shared();
    let spawner = Spawner::start().unwrap();
    let mut backends: BTreeMap<String, Arc<dyn Backend>> = BTreeMap::new();
    for (id, def) in &cfg.runtimes {
        backends.insert(
            id.clone(),
            Arc::new(
                LlamaCpp::new(
                    id,
                    def.server.clone(),
                    PathBuf::from(env!("CARGO_BIN_EXE_lazyllama")),
                    spawner.clone(),
                    200,
                )
                .unwrap(),
            ),
        );
    }
    let state_dir = dir.0.join("state");
    let inst = Instances::new(
        cfg,
        backends,
        vec![("PATH".into(), "/usr/bin:/bin".into())],
        MainCfg {
            port,
            router_ini,
            state_dir: state_dir.clone(),
            key_file,
            api_key: KEY.into(),
        },
        shared.clone(),
    )
    .unwrap();
    Rig {
        dir,
        inst,
        shared,
        port,
        state_dir,
    }
}

fn records(r: &Rig) -> Vec<Value> {
    std::fs::read_to_string(r.dir.0.join("record.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn of_kind(r: &Rig, kind: &str) -> Vec<Value> {
    records(r)
        .into_iter()
        .filter(|e| e["kind"] == kind)
        .collect()
}

fn argv(r: &Rig) -> Vec<String> {
    let all = of_kind(r, "argv");
    assert_eq!(all.len(), 1, "one runtime start: {all:?}");
    all[0]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

async fn up(r: &Rig) {
    let mut rx = r.inst.ready_rx();
    tokio::time::timeout(
        Duration::from_secs(15),
        rx.wait_for(|s| *s == UpstreamState::Up),
    )
    .await
    .unwrap_or_else(|_| panic!("never healthy:\n{:?}", r.shared.recent_logs()))
    .unwrap();
    for _ in 0..100 {
        if r.shared.state() == DaemonState::Ready {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("daemon never READY: {:?}", r.shared.state());
}

fn http(r: &Rig, path: &str) -> reqwest::RequestBuilder {
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    c.post(format!("http://127.0.0.1:{}{path}", r.port))
        .bearer_auth(KEY)
}

async fn models(r: &Rig) -> Value {
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    c.get(format!("http://127.0.0.1:{}/models", r.port))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

fn window<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
    a.iter()
        .position(|x| x == flag)
        .and_then(|i| a.get(i + 1))
        .map(String::as_str)
}

const SCENARIO: &str = "[[models]]\nid = \"A\"\n\n[[models]]\nid = \"B\"\n";

/// Verifies: REQ-RT-022/AC1, REQ-RT-018/AC2, REQ-RT-009/AC1
#[tokio::test]
async fn router_argv_has_models_max_1_and_no_autoload() {
    let r = rig(Path::new(ROUTER_HELP), SCENARIO, None);
    let unit = r.inst.unit_for(R1, None).unwrap();
    r.inst.start_main(unit.clone()).await.unwrap();
    up(&r).await;
    let a = argv(&r);
    assert_eq!(window(&a, "--models-max"), Some("1"), "{a:?}");
    assert!(a.iter().any(|x| x == "--no-models-autoload"), "{a:?}");
    assert_eq!(window(&a, "--host"), Some("127.0.0.1"), "{a:?}");
    assert_eq!(
        window(&a, "--port"),
        Some(r.port.to_string().as_str()),
        "{a:?}"
    );
    assert!(
        !a.iter().any(|x| x == "--alias"),
        "router mode has no alias: {a:?}"
    );
    // the preset comes from the profiles, in the state dir, in the env group of the unit
    let ini = window(&a, "--models-preset").unwrap();
    let hash: String = unit.env_hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        Path::new(ini),
        r.state_dir.join(format!("presets/{R1}-{}.ini", &hash[..8]))
    );
    assert_eq!(
        std::fs::read_to_string(ini).unwrap(),
        "[A]\nctx-size = 4096\nmodel = /m/a.gguf\n\n[B]\nmodel = /m/b.gguf\nn-gpu-layers = 99\n\n"
    );
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn a_runtime_without_the_flag_is_not_given_it() {
    // The default help lists the router flags but not `--no-models-autoload`.
    let none = ShortDir::new("hp");
    let help = none.0.join("help.txt");
    std::fs::write(
        &help,
        "  --models-preset PATH  p\n  --models-max N  m\n  -c, --ctx-size N  ctx\n  -ngl, --n-gpu-layers N  l\n",
    )
    .unwrap();
    let r = rig(&help, SCENARIO, None);
    r.inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap();
    up(&r).await;
    let a = argv(&r);
    assert_eq!(window(&a, "--models-max"), Some("1"), "{a:?}");
    assert!(!a.iter().any(|x| x == "--no-models-autoload"), "{a:?}");
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn the_operators_own_router_ini_is_passed_on_and_never_written() {
    let dir = ShortDir::new("ri");
    let ini = dir.0.join("router.ini");
    std::fs::write(&ini, "[X]\nmodel = x.gguf\n").unwrap();
    let r = rig(
        Path::new(ROUTER_HELP),
        SCENARIO,
        Some(ini.display().to_string()),
    );
    r.inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap();
    up(&r).await;
    let a = argv(&r);
    assert_eq!(window(&a, "--models-preset"), Some(ini.to_str().unwrap()));
    assert_eq!(
        std::fs::read_to_string(&ini).unwrap(),
        "[X]\nmodel = x.gguf\n"
    );
    assert!(
        !r.state_dir.exists(),
        "nothing generated beside a given file"
    );
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn unloaded_model_is_never_autoloaded() {
    let r = rig(Path::new(ROUTER_HELP), SCENARIO, None);
    r.inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap();
    up(&r).await;
    let resp = http(&r, "/v1/chat/completions")
        .json(&json!({"model": "A", "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status().as_u16(),
        400,
        "the runtime refuses to autoload"
    );
    assert_eq!(
        of_kind(&r, "autoload_refused").len(),
        1,
        "{:?}",
        records(&r)
    );
    let states = parse_models(&models(&r).await);
    assert!(
        states.iter().all(|m| m.state == Ok(UnitState::Unloaded)),
        "nothing was loaded by the request: {states:?}"
    );
    // a load that goes through the daemon works
    r.inst.load_model("A", LoadPath::NativeApi).await.unwrap();
    assert_eq!(ready_ids(&models(&r).await), ["A"]);
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-022/AC3
#[tokio::test]
async fn foreign_loaded_model_sets_degraded_and_is_unloaded() {
    let r = rig(Path::new(ROUTER_HELP), SCENARIO, None);
    let pid = r
        .inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap();
    up(&r).await;
    r.inst.load_model("A", LoadPath::NativeApi).await.unwrap();
    assert!(r.inst.foreign_models().await.unwrap().is_empty());
    assert!(r.inst.reconcile_foreign().await.unwrap().is_empty());
    assert_eq!(r.shared.state(), DaemonState::Ready, "nothing to reconcile");
    // someone loads B around the daemon
    let resp = http(&r, "/models/load")
        .json(&json!({"model": "B"}))
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success());
    assert_eq!(ready_ids(&models(&r).await), ["A", "B"]);

    assert_eq!(r.inst.foreign_models().await.unwrap(), ["B"]);
    let unloaded = r.inst.reconcile_foreign().await.unwrap();
    assert_eq!(unloaded, ["B"]);
    assert_eq!(r.shared.state(), DaemonState::Degraded);
    assert!(
        r.shared
            .recent_logs()
            .iter()
            .any(|l| l.contains("ANOMALY") && l.contains("\"B\"")),
        "{:?}",
        r.shared.recent_logs()
    );
    // exactly the router's unload endpoint, for exactly B; the runtime process is untouched
    let unloads: Vec<String> = of_kind(&r, "request")
        .iter()
        .filter(|e| e["path"] == "/models/unload")
        .map(|e| e["body"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(unloads.len(), 1, "{unloads:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&unloads[0]).unwrap(),
        json!({"model": "B"})
    );
    assert_eq!(r.inst.main_pid().await, Some(pid));
    assert_eq!(ready_ids(&models(&r).await), ["A"], "A is the daemon's own");
    assert!(r.inst.foreign_models().await.unwrap().is_empty());
    r.inst.stop_main().await.unwrap();
}

/// Verifies: REQ-RT-009/AC2
#[tokio::test]
async fn single_model_argv_has_alias() {
    // Help text of a runtime with no router.
    let d = ShortDir::new("hs");
    let help = d.0.join("help.txt");
    std::fs::write(
        &help,
        "  --alias STRING  set alias\n  --host HOST  h\n  -c, --ctx-size N  ctx\n",
    )
    .unwrap();
    let r = rig(&help, "", None);
    r.inst
        .start_main(r.inst.unit_for(R1, Some("A")).unwrap())
        .await
        .unwrap();
    up(&r).await;
    let a = argv(&r);
    assert_eq!(window(&a, "--alias"), Some("A"), "{a:?}");
    assert_eq!(window(&a, "--model"), Some("/m/a.gguf"), "{a:?}");
    assert_eq!(window(&a, "--ctx-size"), Some("4096"), "{a:?}");
    assert_eq!(window(&a, "--host"), Some("127.0.0.1"), "{a:?}");
    assert!(!a.iter().any(|x| x.starts_with("--models-")), "{a:?}");
    r.inst.stop_main().await.unwrap();
    // with no router a start with no profile has no model to serve
    let e = r
        .inst
        .start_main(r.inst.unit_for(R1, None).unwrap())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("no router"), "{e}");
}
