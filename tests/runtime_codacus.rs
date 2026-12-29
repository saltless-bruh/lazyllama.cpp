#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.13: the Codacus capability mappings, read from the committed captures of that build and of
//! upstream. No test starts a real `llama-server`: the daemon test runs the fake runtime, which
//! prints the captured help.
mod common;

use common::DaemonProc;
use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::fake_bin;
use lazyllama::config::{Env, Profile, RuntimeDef, parse_v2};
use lazyllama::model::params::{self, OffValue, PARAMS, derive_baseline};
use lazyllama::runtime::capability::{CapabilitySet, from_help, probe};
use lazyllama::runtime::env;
use lazyllama::runtime::preset::{self, PresetEntry, PresetFormat};
use lazyllama::runtime::resolved::resolve_args_with;
use lazyllama::runtime::tuner_controls::controls_of;
use lazyllama::runtime::validate::{self, ServeMode};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

const CODACUS: &str = "codacus/27c54b4bb";
const UPSTREAM: &str = "upstream/8cef8201a";
/// The capabilities that the mappings of this task decide.
const MAPPED: [&str; 5] = [
    "async_cpu_split",
    "moe_cache",
    "moe_cache_profile",
    "mtp",
    "turboquant_kv",
];

fn path(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(rel)
}

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(path(rel)).unwrap()
}

fn codacus_help() -> String {
    fixture(&format!("{CODACUS}/llama-server.help.txt"))
}

fn codacus() -> CapabilitySet {
    from_help(
        &codacus_help(),
        &fixture(&format!("{CODACUS}/llama-server.version.txt")),
    )
}

fn upstream() -> CapabilitySet {
    from_help(
        &fixture(&format!("{UPSTREAM}/help.txt")),
        &fixture(&format!("{UPSTREAM}/version.txt")),
    )
}

fn present_map(set: &CapabilitySet) -> BTreeMap<String, bool> {
    set.iter()
        .map(|(n, c)| (n.to_string(), c.present))
        .collect()
}

fn expected(present: &[&str], absent: &[&str]) -> BTreeMap<String, bool> {
    let yes = present.iter().map(|n| (n.to_string(), true));
    yes.chain(absent.iter().map(|n| (n.to_string(), false)))
        .collect()
}

/// A profile of the runtime `r` with `body` (TOML lines).
fn profile(body: &str) -> Profile {
    let env = |_: &str| None;
    let e: Env = &env;
    let text = format!(
        "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\
         [profiles.A]\nruntime = \"r\"\nmodel = \"/m/a.gguf\"\n{body}"
    );
    let mut cfg = parse_v2(&text, Path::new("/cfg/config.toml"), e).unwrap();
    cfg.profiles.remove("A").unwrap()
}

/// Verifies: REQ-RT-004/AC1, REQ-RT-004/AC2, REQ-RT-005/AC2
#[test]
fn codacus_fixture_exact_set_and_variants() {
    let help = codacus_help();
    let set = codacus();
    let want = expected(
        &[
            "alias",
            "api_key",
            "async_cpu_split",
            "cpu_moe",
            "draft_model",
            "embedding",
            "jinja",
            "metrics",
            "moe_cache",
            "moe_cache_profile",
            "mtp",
            "native_router",
            "no_autoload",
            "override_tensor",
            "rerank",
            "turboquant_kv",
        ],
        &[],
    );
    assert_eq!(present_map(&set), want);
    assert_eq!(set.variant("moe_cache"), Some("slots"));
    assert_eq!(set.variant("moe_cache_profile"), None);
    assert_eq!(set.variant("async_cpu_split"), Some("default-on"));
    assert_eq!(set.variant("mtp"), Some("draft-mtp"));
    assert_eq!(set.variant("turboquant_kv"), Some("turbo2,turbo3,turbo4"));

    let lines: Vec<&str> = help.lines().map(str::trim).collect();
    for (name, c) in set.iter() {
        let ev = c.evidence.as_deref().unwrap();
        assert!(
            ev.split(" | ").all(|part| lines.contains(&part)),
            "{name}: evidence {ev:?} is not made of lines of the help text"
        );
    }
    let ev = |n: &str| set.get(n).and_then(|c| c.evidence.clone()).unwrap();
    assert!(ev("moe_cache").contains("--moe-cache-slots N"));
    assert!(ev("moe_cache_profile").contains("--moe-cache-profile FNAME"));
    assert!(ev("async_cpu_split").contains("--no-sched-async-cpu"));
    assert!(ev("async_cpu_split").contains("(default: true)"));
    assert!(ev("mtp").contains("draft-mtp"));
    assert!(ev("turboquant_kv").contains("turbo2, turbo3, turbo4"));
    // the type list that runs over two lines is read whole
    let types = set.choices("--cache-type-k").unwrap();
    assert!(
        types.contains(&"f32".to_string()) && types.contains(&"turbo4".to_string()),
        "{types:?}"
    );
}

/// Verifies: REQ-RT-005/AC2
///
/// Upstream has none of the five: its `--spec-type` list holds no `draft-mtp`, its KV type
/// lists no `turbo*` value.
#[test]
fn upstream_fixture_has_none_of_the_mapped_capabilities() {
    let set = upstream();
    let want = expected(
        &[
            "alias",
            "api_key",
            "cpu_moe",
            "draft_model",
            "embedding",
            "jinja",
            "metrics",
            "native_router",
            "no_autoload",
            "override_tensor",
            "rerank",
        ],
        &MAPPED,
    );
    assert_eq!(present_map(&set), want);
    for name in MAPPED {
        let c = set.get(name).unwrap();
        assert!(c.evidence.as_deref().is_some_and(|e| !e.is_empty()));
    }
}

/// Verifies: REQ-MOE-011/AC1
///
/// A name that the help of the build does not hold means an absent capability, with a reason:
/// taking one name out of the captured help removes exactly the capability of that name.
#[test]
fn absent_names_mean_absent_capability() {
    let full = present_map(&codacus());
    for (capability, from, to) in [
        ("moe_cache", "--moe-cache-slots", "--unrelated-slots"),
        ("moe_cache_profile", "--moe-cache-profile", "--unrelated"),
        ("async_cpu_split", "--no-sched-async-cpu", "--unrelated"),
        ("mtp", "draft-mtp,", ""),
        ("turboquant_kv", "turbo2, turbo3, turbo4", "bf16"),
    ] {
        let help = codacus_help();
        assert!(help.contains(from), "{from} is not in the fixture");
        let set = from_help(&help.replace(from, to), "");
        assert_eq!(full.get(capability), Some(&true), "{capability}");
        let mut want = full.clone();
        want.insert(capability.to_string(), false);
        assert_eq!(present_map(&set), want, "without {from}");
        let why = set.get(capability).unwrap().evidence.as_deref().unwrap();
        assert!(!why.is_empty());
    }
}

/// Verifies: REQ-RT-004/AC2
///
/// A capability with variants records the variant; the evidence names its flag. The MiB
/// spelling of the cache (DEC-17) is not in either captured build.
#[test]
fn variants_are_named_with_their_flag() {
    let help = "\
--sched-async-cpu, --no-sched-async-cpu
                                        run CPU splits on a worker thread (default:
                                        true)
--moe-cache-slots N                     routed experts per layer
";
    let set = from_help(help, "");
    assert_eq!(set.variant("async_cpu_split"), Some("default-on"));
    assert_eq!(set.variant("moe_cache"), Some("slots"));
    let off = from_help(&help.replace("true)", "false)"), "");
    assert_eq!(off.variant("async_cpu_split"), Some("default-off"));
    let sized = from_help("--moe-cache SIZE   expert cache in MiB\n", "");
    assert_eq!(sized.variant("moe_cache"), Some("mib"));
    let split = "--spec-type none,draft-simple,\n                        draft-mtp\n";
    assert_eq!(from_help(split, "").variant("mtp"), Some("draft-mtp"));
    // a name in a description decides nothing
    let prose = "--spec-type none,ngram-cache\n                        not draft-mtp\n";
    assert!(!from_help(prose, "").has("mtp"));
}

/// Verifies: REQ-RT-003/AC1
///
/// The cache size is written with the spelling of the probed variant, into the arguments and
/// the preset. With the capability from an override the variant is unknown: refused with why.
#[test]
fn the_cache_capacity_is_written_by_variant() {
    let p = profile("moe_cache_capacity = 8\n");
    let args = resolve_args_with(&p, &codacus()).unwrap();
    assert_eq!(args.args, ["--moe-cache-slots", "8"]);
    assert_eq!(args.preset, [("moe-cache-slots".into(), "8".into())]);
    let mib = from_help("--moe-cache SIZE   expert cache in MiB\n", "");
    let args = resolve_args_with(&p, &mib).unwrap();
    assert_eq!(args.args, ["--moe-cache", "8"]);

    let mut forced = upstream();
    forced
        .apply_overrides(&BTreeMap::from([("moe_cache".to_string(), true)]))
        .unwrap();
    let e = validate::profile(&p, &forced, ServeMode::Router).unwrap_err();
    assert_eq!(e.params, ["moe_cache_capacity"]);
    assert!(e.reasons[0].contains("variant"), "{e}");
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
///
/// A `turbo*` KV type needs `turboquant_kv`; the other types do not.
#[test]
fn a_turbo_kv_type_needs_the_capability() {
    for name in ["cache_type_k", "cache_type_v"] {
        let turbo = profile(&format!("{name} = \"turbo3\"\n"));
        validate::profile(&turbo, &codacus(), ServeMode::Router).unwrap();
        let e = validate::profile(&turbo, &upstream(), ServeMode::Router).unwrap_err();
        assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING");
        assert_eq!(e.params, [name]);
        assert!(e.reasons[0].contains("turboquant_kv"), "{e}");
        let plain = profile(&format!("{name} = \"q8_0\"\n"));
        validate::profile(&plain, &upstream(), ServeMode::Router).unwrap();
    }
}

/// Verifies: REQ-TUI-004/AC1
#[test]
fn the_tuner_offers_the_values_of_this_build() {
    let choices = |caps: CapabilitySet, name: &str| {
        let views = controls_of(&profile(""), &Ok(caps), &[]);
        let v = views.into_iter().find(|v| v.param == name).unwrap();
        (v.enabled, v.choices)
    };
    let (on, types) = choices(codacus(), "cache_type_v");
    assert!(on && types.contains(&"turbo2".to_string()), "{types:?}");
    let (on, specs) = choices(codacus(), "spec_type");
    assert!(on && specs.contains(&"draft-mtp".to_string()), "{specs:?}");
    assert!(!choices(upstream(), "spec_type").0);
}

fn runtime_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

/// Verifies: REQ-PROF-006/AC2
#[test]
fn baseline_passes_no_sched_async_cpu_if_fixture_confirms() {
    let p = profile("moe_cache_capacity = 8\nspec_type = \"draft-mtp\"\n");
    let base = derive_baseline(&p, &codacus());
    assert_eq!(base.extra_args, ["--no-sched-async-cpu"]);
    assert!(base.params.is_empty(), "{:?}", base.params);
    assert!(params::baseline_gaps(&base, &codacus(), &runtime_env()).is_empty());
    validate::profile(&base, &codacus(), ServeMode::Router).unwrap();
    let args = resolve_args_with(&base, &codacus()).unwrap();
    assert!(args.args.contains(&"--no-sched-async-cpu".to_string()));

    let base = derive_baseline(&p, &upstream());
    assert!(base.extra_args.is_empty(), "{:?}", base.extra_args);
}

fn arb_value() -> impl Strategy<Value = toml::Value> {
    prop_oneof![
        any::<bool>().prop_map(toml::Value::Boolean),
        (0i64..100).prop_map(toml::Value::Integer),
        prop_oneof![Just("turbo3"), Just("q8_0"), Just("draft-mtp")]
            .prop_map(|s| toml::Value::String(s.to_string())),
    ]
}

fn arb_profile() -> impl Strategy<Value = Profile> {
    let names: Vec<&'static str> = PARAMS.iter().map(|p| p.name).collect();
    proptest::collection::btree_map(proptest::sample::select(names), arb_value(), 0..12).prop_map(
        |params| {
            let mut p = profile("");
            p.params = params
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
            p
        },
    )
}

proptest! {
    /// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC3
    #[test]
    fn baseline_with_the_real_capability_sets(p in arb_profile(), real in any::<bool>()) {
        let caps = if real { codacus() } else { upstream() };
        let base = derive_baseline(&p, &caps);
        for spec in PARAMS {
            let Some(opt) = spec.optimization else { continue };
            match opt.off {
                OffValue::Unset => prop_assert!(!base.params.contains_key(spec.name)),
                OffValue::Value(v) => {
                    let got = base.params.get(spec.name).and_then(toml::Value::as_str);
                    prop_assert!(got.is_none_or(|g| g == v));
                }
                OffValue::Flag(flag) => {
                    prop_assert!(!base.params.contains_key(spec.name));
                    prop_assert_eq!(base.extra_args.iter().any(|a| a == flag), real);
                }
            }
        }
        prop_assert_eq!(&derive_baseline(&base, &caps), &base);
    }
}

/// The two captured builds differ only in what the mappings decide: the rest of the backend is
/// the same code for both (REQ-RT-015/AC1 is proven by inspection; this is a guard on it).
#[test]
fn codacus_adds_only_mappings() {
    let (a, b) = (present_map(&upstream()), present_map(&codacus()));
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    let differ: Vec<&str> = a
        .keys()
        .filter(|k| a[*k] != b[*k])
        .map(String::as_str)
        .collect();
    assert_eq!(differ, MAPPED);
}

/// Verifies: REQ-RT-006/AC2
///
/// Both forms of the version line give the build; any other line gives none.
#[test]
fn both_version_forms_give_a_build() {
    assert_eq!(
        codacus().build(),
        Some("0.3.0-dev (build 10818, commit 27c54b4bb)")
    );
    assert_eq!(upstream().build(), Some("9105 (8cef8201a)"));
    for bad in [
        "version: unknown\n",
        "version: 1.2 (abc)\n",
        "version: x (build y, commit abc)\n",
        "Device 0: NVIDIA, compute capability 8.6\n",
    ] {
        assert_eq!(from_help("", bad).build(), None, "{bad:?}");
    }
}

/// Verifies: REQ-RT-006/AC1, REQ-RT-006/AC2
#[tokio::test]
async fn the_commit_of_the_new_version_form_is_checked_against_the_tree() {
    use lazyllama::runtime::fingerprint::compute;
    let commit = "27c54b4bb0000000000000000000000000000000";
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), format!("{commit}\n")).unwrap();
    let def: RuntimeDef = toml::from_str(&format!(
        "type = \"llama.cpp\"\nserver = \"/bin/true\"\nroot = {:?}\n",
        dir.path().display().to_string()
    ))
    .unwrap();
    let fp = compute("r", &def, codacus()).await;
    assert_eq!(fp.commit.value.as_deref(), Some(commit));
    assert!(
        fp.commit.source.contains("confirms it (27c54b4bb)"),
        "{}",
        fp.commit.source
    );
    assert_eq!(fp.compiler.value.as_deref(), Some("GNU 13.3.0"));
    assert!(fp.build_date.value.is_none() && !fp.build_date.source.is_empty());
    assert!(fp.cuda_version.value.is_none() && !fp.cuda_version.source.is_empty());
}

fn executable(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// Verifies: REQ-RT-003/AC1
///
/// The presence of a tool is its executable file. Neither tool is run: `llama-bench` has no
/// `--version` and `llama-moe-trace` prints device lines before its help.
#[tokio::test]
async fn a_probe_does_not_run_the_tools() {
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    let body = format!("#!/bin/sh\necho x >> {}\nexit 1\n", ran.display());
    let bench = executable(dir.path(), "llama-bench", &body);
    let trace = executable(dir.path(), "llama-moe-trace", &body);
    let server = dir.path().join("llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    let hermetic = env::build(&[], &BTreeMap::new(), &BTreeMap::new()).0;
    let mut tries = 0;
    let set = loop {
        match probe(&server, &hermetic, Some(&bench), Some(&trace)).await {
            Ok(s) => break s,
            // "text file busy": another test thread forked while the copy was open
            Err(e) if tries < 100 => {
                assert!(e.to_string().contains("Text file busy"), "{e}");
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("{e}"),
        }
    };
    assert!(set.has("moe_trace"));
    assert!(!ran.exists(), "a tool was run");
}

/// Two runtimes on the fake: `cod` prints the captured Codacus help, `up` the upstream one.
struct World {
    d: DaemonProc,
    dir: ShortDir,
}

async fn world() -> World {
    world_with("", "moe_cache_capacity = 8\n").await
}

/// `world` with more variables in `up`'s env (`, K = "v"`) and `body` for its profile `U`.
async fn world_with(up_env: &str, body: &str) -> World {
    let dir = ShortDir::new("cx");
    let scenario = dir.0.join("scenario.toml");
    std::fs::write(
        &scenario,
        "[[models]]\nid = \"C\"\n\n[[models]]\nid = \"U\"\n",
    )
    .unwrap();
    let q = |p: &Path| format!("{:?}", p.display().to_string());
    let runtime = |id: &str, help: PathBuf, version: PathBuf, more: &str| {
        let rec = dir.0.join(format!("{id}.jsonl"));
        std::fs::write(&rec, "").unwrap();
        format!(
            "[runtimes.{id}]\ntype = \"llama.cpp\"\nserver = {}\nenv = {{ FAKE_SCENARIO = {}, \
             FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}{more} }}\n\n",
            q(fake_bin()),
            q(&scenario),
            q(&rec),
            q(&help),
            q(&version),
        )
    };
    let profile = |id: &str, rt: &str, body: &str| {
        let model = dir.0.join(format!("{id}.gguf"));
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&[0u8; 28]);
        std::fs::write(&model, bytes).unwrap();
        format!(
            "[profiles.{id}]\nruntime = \"{rt}\"\nmodel = {}\nest_vram_gb = 0.1\n\
             est_ram_gb = 0.1\n{body}\n",
            q(&model)
        )
    };
    let (control, upstream) = (free_port(), free_port());
    let cfg = format!(
        "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"cod\"\n\n\
         [security]\nrequire_auth = false\n\n[upstream]\nport = {upstream}\n\n\
         [oracle]\nreserve_vram_gb = 0.0\nreserve_ram_gb = 0.0\n\n{}{}{}{}",
        runtime(
            "cod",
            path(&format!("{CODACUS}/llama-server.help.txt")),
            path(&format!("{CODACUS}/llama-server.version.txt")),
            ""
        ),
        runtime(
            "up",
            path(&format!("{UPSTREAM}/help.txt")),
            path(&format!("{UPSTREAM}/version.txt")),
            up_env
        ),
        profile("C", "cod", "moe_cache_capacity = 8\n"),
        profile("U", "up", body),
    );
    let d = DaemonProc::start_config(control, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    let w = World { d, dir };
    w.healthy().await;
    w
}

impl World {
    async fn healthy(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let s: Value = reqwest::get(self.d.url("/v1/status"))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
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

    /// The argument lists with which the runtime `id` was started.
    fn starts(&self, id: &str) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.dir.0.join(format!("{id}.jsonl")))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["kind"] == "argv")
            .map(|e| serde_json::from_value(e["argv"].clone()).unwrap())
            .collect()
    }
}

fn said(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// Verifies: REQ-RT-008/AC2, REQ-RT-004/AC2
///
/// Through a real daemon: the profile with the MoE cache runs on the Codacus help with the
/// slots key in the router's preset; on the upstream help it is refused before any start.
#[tokio::test]
async fn the_daemon_starts_the_cache_with_slots_and_refuses_it_on_upstream() {
    let w = world().await;
    let o = w.cli(&["profile", "apply", "C"]);
    assert_eq!(o.status.code(), Some(0), "{}\n{}", said(&o), w.d.log());
    let starts = w.starts("cod");
    let argv = starts.last().expect("cod was started");
    let at = argv.iter().position(|a| a == "--models-preset").unwrap();
    let preset = std::fs::read_to_string(&argv[at + 1]).unwrap();
    assert!(preset.contains("moe-cache-slots = 8"), "{preset}");

    let o = w.cli(&["profile", "apply", "U", "--json"]);
    assert_ne!(o.status.code(), Some(0), "{}", said(&o));
    let text = said(&o);
    assert!(text.contains("RUNTIME_CAPABILITY_MISSING"), "{text}");
    assert!(text.contains("moe_cache_capacity"), "{text}");
    assert!(w.starts("up").is_empty(), "upstream was started");
}

/// The draft KV type options, every spelling that the captured helps give them.
const DRAFT_KV: [&str; 6] = [
    "--spec-draft-type-k",
    "-ctkd",
    "--cache-type-k-draft",
    "--spec-draft-type-v",
    "-ctvd",
    "--cache-type-v-draft",
];

fn layer(body: &str) -> RuntimeDef {
    toml::from_str(&format!(
        "type = \"llama.cpp\"\nserver = \"/bin/true\"\n{body}"
    ))
    .unwrap()
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
///
/// A draft KV type in `extra_args` is judged by the values that the help lists for that option.
#[test]
fn a_turbo_draft_kv_type_in_extra_args_needs_the_capability() {
    for flag in DRAFT_KV {
        for body in [
            format!("extra_args = [\"{flag}\", \"turbo3\"]\n"),
            format!("extra_args = [\"{flag}=turbo3\"]\n"),
        ] {
            let p = profile(&body);
            for mode in [ServeMode::Router, ServeMode::Single] {
                validate::profile(&p, &codacus(), mode).unwrap();
                let e = validate::profile(&p, &upstream(), mode).unwrap_err();
                assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING", "{body}");
                assert_eq!(e.params, [flag], "{body}");
                assert!(e.reasons[0].contains("turboquant_kv"), "{e}");
            }
        }
        let plain = profile(&format!("extra_args = [\"{flag}\", \"q8_0\"]\n"));
        validate::profile(&plain, &upstream(), ServeMode::Router).unwrap();
    }
    // a value that the help of the build does not list for this option
    let p = profile("extra_args = [\"-ctkd\", \"turbo9\"]\n");
    let e = validate::profile(&p, &codacus(), ServeMode::Router).unwrap_err();
    assert!(e.reasons[0].contains("lists no"), "{e}");
}

/// Verifies: REQ-RT-008/AC2
#[test]
fn the_value_of_a_credential_flag_is_not_read_as_a_kv_type() {
    // set on the parsed profile: a config file with a literal key is invalid (REQ-SEC-003/AC3)
    let mut p = profile("");
    p.extra_args = ["--api-key", "turbo-s3cret", "-ctkd", "turbo3"]
        .map(String::from)
        .into();
    let e = validate::profile(&p, &upstream(), ServeMode::Router).unwrap_err();
    assert_eq!(e.params, ["-ctkd"], "{e}");
    assert!(!format!("{e:?}").contains("s3cret"), "{e:?}");
}

/// Verifies: REQ-RT-008/AC1, REQ-RT-008/AC2
///
/// The preset globals of a router and the env of the runtime and of the profile are judged by
/// the same rule. The env names are the ones the help gives for the options.
#[test]
fn a_turbo_kv_type_in_preset_globals_or_env_needs_the_capability() {
    let plain = profile("");
    let judge = |p: &Profile, def: &RuntimeDef, caps: CapabilitySet, mode| {
        validate::profile_on(p, Some(def), &caps, mode)
    };
    for key in [
        "cache-type-k",
        "ctv",
        "cache-type-k-draft",
        "LLAMA_ARG_CACHE_TYPE_V",
    ] {
        let def = layer(&format!("preset_globals = {{ {key} = \"turbo3\" }}\n"));
        judge(&plain, &def, codacus(), ServeMode::Router).unwrap();
        let e = judge(&plain, &def, upstream(), ServeMode::Router).unwrap_err();
        assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING", "{key}");
        assert_eq!(e.params, [format!("preset_globals.{key}")], "{e}");
        // a single-model server has no preset
        judge(&plain, &def, upstream(), ServeMode::Single).unwrap();
    }
    for name in [
        "LLAMA_ARG_CACHE_TYPE_K",
        "LLAMA_ARG_CACHE_TYPE_V",
        "LLAMA_ARG_SPEC_DRAFT_CACHE_TYPE_K",
        "LLAMA_ARG_SPEC_DRAFT_CACHE_TYPE_V",
    ] {
        let def = layer(&format!("env = {{ {name} = \"turbo3\" }}\n"));
        let own = profile(&format!("process_env = {{ {name} = \"turbo3\" }}\n"));
        for (p, def) in [(&plain, &def), (&own, &layer(""))] {
            for mode in [ServeMode::Router, ServeMode::Single] {
                let e = judge(p, def, upstream(), mode).unwrap_err();
                assert_eq!(e.code, "RUNTIME_CAPABILITY_MISSING", "{name}");
                assert_eq!(e.params, [name], "{e}");
            }
        }
        // the profile's value wins over the runtime's
        let over = profile(&format!("process_env = {{ {name} = \"f16\" }}\n"));
        judge(&over, &def, upstream(), ServeMode::Router).unwrap();
    }
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// An env name that the help gives for an optimization turns it on as its flag does: the
/// baseline drops it from the profile, and names it as a gap when the runtime's env sets it.
#[test]
fn baseline_drops_the_env_names_of_optimizations() {
    let names = [
        "LLAMA_ARG_MOE_CACHE_SLOTS",
        "LLAMA_ARG_SPEC_TYPE",
        "LLAMA_ARG_CACHE_TYPE_K",
        "LLAMA_ARG_SPEC_DRAFT_MODEL",
    ];
    let env: Vec<String> = names.iter().map(|n| format!("{n} = \"1\"")).collect();
    let p = profile(&format!(
        "process_env = {{ {}, LLAMA_ARG_THREADS = \"4\" }}\n",
        env.join(", ")
    ));
    let base = derive_baseline(&p, &codacus());
    let kept: Vec<&str> = base.process_env.keys().map(String::as_str).collect();
    assert_eq!(kept, ["LLAMA_ARG_THREADS"]);
    assert_eq!(derive_baseline(&base, &codacus()), base);
    assert!(params::baseline_gaps(&base, &codacus(), &runtime_env()).is_empty());

    let runtime: BTreeMap<String, String> = names
        .iter()
        .map(|n| (n.to_string(), "1".to_string()))
        .collect();
    let gaps = params::baseline_gaps(&base, &codacus(), &runtime);
    for name in names {
        assert!(gaps.iter().any(|(_, why)| why.contains(name)), "{gaps:?}");
    }
    let off = BTreeMap::from([("LLAMA_ARG_CACHE_TYPE_K".to_string(), "f16".to_string())]);
    assert!(params::baseline_gaps(&base, &codacus(), &off).is_empty());
}

fn globals(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// A preset global reaches the baseline's section unless that section writes the option. Each
/// one that turns an optimization on is named, in every spelling of the registry and the help,
/// and never with its value.
#[test]
fn a_preset_global_that_turns_an_optimization_on_is_named_as_a_gap() {
    let on = [
        "moe-cache-slots",
        "moe-cache",
        "spec-type",
        "model-draft",
        "md",
        "spec-draft-model",
        "hf-repo-draft",
        "spec-draft-hf",
        "hfd",
        "draft-max",
        "draft",
        "spec-draft-n-max",
        "draft-min",
        "cache-type-k",
        "ctv",
        "LLAMA_ARG_MOE_CACHE_SLOTS",
        "LLAMA_ARG_SPEC_DRAFT_HF_REPO",
    ];
    let base = derive_baseline(&profile(""), &codacus());
    for key in on {
        let gaps = params::preset_global_gaps(&base, &codacus(), &globals(&[(key, "s3cret")]));
        assert_eq!(gaps.len(), 1, "{key}: {gaps:?}");
        assert!(gaps[0].1.contains(&format!("sets {key};")), "{gaps:?}");
        assert!(gaps[0].1.contains("preset_globals"), "{gaps:?}");
        assert!(!format!("{gaps:?}").contains("s3cret"), "{gaps:?}");
    }
    // a registry spelling counts whether or not this build's help lists it
    let gaps = params::preset_global_gaps(
        &base,
        &upstream(),
        &globals(&[("moe-cache-slots", "8"), ("draft-max", "8")]),
    );
    assert_eq!(gaps.len(), 2, "{gaps:?}");
    // what turns nothing on
    let off = globals(&[
        ("threads", "4"),
        ("cache-type-k", "f16"),
        ("no-sched-async-cpu", "true"),
        ("sched-async-cpu", "false"),
    ]);
    let gaps = params::preset_global_gaps(&base, &codacus(), &off);
    assert!(gaps.is_empty(), "{gaps:?}");
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// What the baseline's own section writes wins over a global and over the runtime's env.
#[test]
fn what_the_baseline_writes_itself_is_no_gap() {
    let p = profile("cache_type_k = \"q8_0\"\n");
    let base = derive_baseline(&p, &codacus());
    let set = globals(&[
        ("cache-type-k", "q8_0"),
        ("ctk", "q8_0"),
        ("sched-async-cpu", "true"),
        ("no-sched-async-cpu", "false"),
    ]);
    let gaps = params::preset_global_gaps(&base, &codacus(), &set);
    assert!(gaps.is_empty(), "{gaps:?}");
    let env = globals(&[("LLAMA_ARG_CACHE_TYPE_K", "q8_0")]);
    assert!(params::baseline_gaps(&base, &codacus(), &env).is_empty());
    // without the switch in the section, the global turns the feature on
    let bare = profile("");
    let set = globals(&[("sched-async-cpu", "true")]);
    let gaps = params::preset_global_gaps(&bare, &codacus(), &set);
    assert_eq!(gaps.len(), 1, "{gaps:?}");
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// A draft model can come from a repository name too: the env name of that is treated as the
/// others are.
#[test]
fn baseline_drops_the_draft_repository_env_name() {
    for caps in [codacus(), upstream()] {
        let name = "LLAMA_ARG_SPEC_DRAFT_HF_REPO";
        let p = profile(&format!("process_env = {{ {name} = \"a/b\" }}\n"));
        let base = derive_baseline(&p, &caps);
        assert!(base.process_env.is_empty(), "{:?}", base.process_env);
        let gaps = params::baseline_gaps(&base, &caps, &globals(&[(name, "a/b")]));
        assert!(gaps.iter().any(|g| g.1.contains(name)), "{gaps:?}");
    }
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// `spec-default` takes no value: the key alone turns speculation on, whatever follows it.
#[test]
fn the_spec_default_global_is_named_whatever_its_value() {
    for caps in [codacus(), upstream()] {
        let base = derive_baseline(&profile(""), &caps);
        for value in ["true", "false", "0", "none"] {
            let set = globals(&[("spec-default", value)]);
            let gaps = params::preset_global_gaps(&base, &caps, &set);
            assert_eq!(gaps.len(), 1, "{value}: {gaps:?}");
            assert_eq!(gaps[0].0, "spec_type", "{gaps:?}");
        }
    }
}

/// Verifies: REQ-PROF-006/AC1
///
/// The baseline drops from `extra_args` what turns an optimization on, with its value, in
/// every form, and nothing else.
#[test]
fn a_baseline_drops_the_optimizations_of_extra_args() {
    let on = [
        "--spec-type",
        "ngram-mod",
        "--moe-cache-slots=8",
        "-md",
        "/m/d.gguf",
        "--spec-default",
        "--hf-repo-draft",
        "a/b",
        "-hfd=a/b",
        "--fim-qwen-7b-spec",
        "--sched-async-cpu",
        "--draft-max",
        "8",
        "--draft-n-min=2",
        "-ctk",
        "q8_0",
    ];
    // flags of their own, values of other flags, and what is switched off already
    let other = [
        "--threads-http",
        "4",
        "--api-key",
        "--spec-default",
        "--seed",
        "-1",
        "--alias=x",
        "--spec-type",
        "none",
        "--moe-cache-slots=0",
    ];
    let mut p = profile("");
    p.extra_args = on.iter().chain(&other).map(|s| s.to_string()).collect();
    for (caps, switch) in [
        (codacus(), Some("--no-sched-async-cpu")),
        (upstream(), None),
    ] {
        let base = derive_baseline(&p, &caps);
        let mut want: Vec<&str> = other.to_vec();
        want.extend(switch);
        assert_eq!(base.extra_args, want);
        assert_eq!(derive_baseline(&base, &caps), base);
        let gaps = params::baseline_gaps(&base, &caps, &runtime_env());
        assert!(!format!("{gaps:?}").contains("extra_args"), "{gaps:?}");
    }
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// A switch with a value after it cannot be taken out without leaving or losing that value:
/// it stays, and is named.
#[test]
fn what_cannot_be_dropped_from_extra_args_safely_is_a_gap() {
    let mut p = profile("");
    p.extra_args = vec!["--spec-default".into(), "stray".into()];
    let base = derive_baseline(&p, &upstream());
    assert_eq!(base.extra_args, p.extra_args);
    let gaps = params::baseline_gaps(&base, &upstream(), &runtime_env());
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert!(gaps[0].1.contains("extra_args"), "{gaps:?}");
    assert!(gaps[0].1.contains("--spec-default"), "{gaps:?}");
    assert!(!gaps[0].1.contains("stray"), "{gaps:?}");
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
///
/// The documented off value turns nothing on.
#[test]
fn an_off_value_is_no_gap() {
    let base = derive_baseline(&profile(""), &codacus());
    let off = globals(&[
        ("spec-type", "none"),
        ("moe-cache-slots", "0"),
        ("cache-type-v", "f16"),
        ("sched-async-cpu", "disabled"),
    ]);
    let gaps = params::preset_global_gaps(&base, &codacus(), &off);
    assert!(gaps.is_empty(), "{gaps:?}");
    let off = globals(&[
        ("LLAMA_ARG_SPEC_TYPE", "none"),
        ("LLAMA_ARG_MOE_CACHE_SLOTS", "0"),
    ]);
    let gaps = params::baseline_gaps(&base, &codacus(), &off);
    assert!(gaps.is_empty(), "{gaps:?}");
    // a build where the feature is off by default: denying the switch turns it on
    let gaps = params::preset_global_gaps(
        &profile(""),
        &codacus(),
        &globals(&[("no-sched-async-cpu", "disabled")]),
    );
    assert_eq!(gaps.len(), 1, "{gaps:?}");
}

/// Verifies: REQ-PROF-006/AC1
///
/// Through a real daemon: the globals of the router are listed in `not_expressed` beside the
/// env gaps, and stay in the config as they are.
#[tokio::test]
async fn the_daemon_lists_a_preset_global_in_not_expressed() {
    let w = world_with(
        "",
        "\n[runtimes.up.preset_globals]\nspec-type = \"ngram-mod\"\nthreads = \"2\"\n",
    )
    .await;
    let o = w.cli(&[
        "profile",
        "derive-baseline",
        "U",
        "--as",
        "U-base",
        "--json",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}\n{}", said(&o), w.d.log());
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let gaps = v["not_expressed"].as_array().unwrap();
    assert_eq!(gaps.len(), 1, "{v}");
    assert_eq!(gaps[0]["param"], "spec_type", "{v}");
    assert!(!v.to_string().contains("ngram-mod"), "{v}");
    let cfg = std::fs::read_to_string(w.d.config_path()).unwrap();
    assert!(cfg.contains("spec-type = \"ngram-mod\""), "{cfg}");
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
#[test]
fn the_router_preset_of_a_derived_baseline_holds_the_switch_and_no_optimization() {
    let p = profile(
        "moe_cache_capacity = 8\nspec_type = \"draft-mtp\"\ndraft_model = \"/m/d.gguf\"\n\
         draft_max = 8\n",
    );
    let base = derive_baseline(&p, &codacus());
    let args = validate::profile(&base, &codacus(), ServeMode::Router).unwrap();
    let entry = PresetEntry {
        id: "A",
        model: &base.model,
        args: &args,
    };
    let text = preset::render(PresetFormat::UPSTREAM_ROUTER, &[entry], &[]).unwrap();
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|l| l.split_once(" = ").map(|(k, _)| k))
        .collect();
    assert!(text.contains("no-sched-async-cpu = true"), "{text}");
    for off in [
        "moe-cache-slots",
        "spec-type",
        "model-draft",
        "draft-max",
        "spec-draft-n-max",
        "cache-type-k",
    ] {
        assert!(!keys.contains(&off), "{off} in {text}");
    }
}

/// Verifies: REQ-RT-008/AC2
///
/// Through a real daemon: a turbo value in the upstream runtime's env or in a draft flag is
/// refused with nothing started and the running runtime left alone.
#[tokio::test]
async fn the_daemon_refuses_a_turbo_kv_type_before_it_stops_anything() {
    let cases = [
        (", LLAMA_ARG_CACHE_TYPE_K = \"turbo3\"", ""),
        ("", "extra_args = [\"-ctkd\", \"turbo3\"]\n"),
    ];
    for (up_env, body) in cases {
        let w = world_with(up_env, body).await;
        for args in [["profile", "apply", "U"], ["runtime", "use", "up"]] {
            let o = w.cli(&[args[0], args[1], args[2], "--json"]);
            assert_ne!(o.status.code(), Some(0), "{args:?}: {}", said(&o));
            let text = said(&o);
            assert!(text.contains("RUNTIME_CAPABILITY_MISSING"), "{text}");
        }
        assert!(w.starts("up").is_empty(), "upstream was started");
        assert_eq!(
            w.starts("cod").len(),
            1,
            "the running runtime was restarted"
        );
        w.healthy().await;
    }
}

/// The flags of each option of a help text, with its section and everything it says.
fn help_options(help: &str) -> Vec<(Vec<String>, String, String)> {
    let mut out: Vec<(Vec<String>, String, String)> = Vec::new();
    let mut section = String::new();
    for raw in help.lines() {
        let line = raw.trim();
        let flags: Vec<String> = line
            .split_whitespace()
            .map(|t| t.trim_end_matches(','))
            .take_while(|t| t.starts_with('-') && !t.trim_start_matches('-').is_empty())
            .map(str::to_string)
            .collect();
        if line.starts_with("-----") {
            section = line.to_string();
        } else if raw.len() - raw.trim_start().len() < 16 && !flags.is_empty() {
            out.push((flags, section.clone(), line.to_string()));
        } else if let Some(last) = out.last_mut() {
            last.2.push('\n');
            last.2.push_str(line);
        }
    }
    out
}

/// Does this option belong to an optimization of a baseline?
fn of_an_optimization(flags: &[String], section: &str, text: &str) -> bool {
    let registry = params::PARAMS
        .iter()
        .filter(|s| s.optimization.is_some())
        .flat_map(|s| {
            let own = match s.flag {
                params::FlagSpec::Flag(f) => Some(f),
                _ => None,
            };
            own.into_iter().chain(s.aliases.iter().copied())
        })
        .chain(
            params::VARIANT_FLAGS
                .iter()
                .flat_map(|(_, v)| v.iter().map(|v| v.0)),
        );
    let known: Vec<&str> = registry.collect();
    let words = [
        "draft",
        "spec-",
        "ngram",
        "lookup",
        "moe-cache",
        "cache-type",
    ];
    section.contains("speculative")
        || text.contains("speculative")
        || text.contains("draft")
        || flags.iter().any(|f| {
            known.contains(&f.as_str())
                || f.ends_with("-spec")
                || words.iter().any(|w| f.contains(w))
        })
}

/// Verifies: REQ-PROF-006/AC1
///
/// Every option of both captured helps that belongs to an optimization is in one of the two
/// lists: it turns something on, with every spelling it has, or it only tunes. A new option or
/// spelling of a later build cannot be missed without this failing.
#[test]
fn every_option_of_an_optimization_is_in_one_of_the_two_lists() {
    let helps = [
        include_str!("fixtures/runtimes/upstream/8cef8201a/help.txt"),
        include_str!("fixtures/runtimes/codacus/27c54b4bb/llama-server.help.txt"),
    ];
    for help in helps {
        let mut seen = 0;
        for (flags, section, text) in help_options(help) {
            if !of_an_optimization(&flags, &section, &text) {
                continue;
            }
            seen += 1;
            let positive: Vec<&str> = flags
                .iter()
                .map(String::as_str)
                .filter(|f| !f.starts_with("--no-"))
                .collect();
            let source = params::TURNS_ON
                .iter()
                .find(|s| positive.iter().any(|f| s.spellings.contains(f)));
            let inert = positive.iter().any(|f| params::INERT.contains(f));
            match source {
                Some(s) => {
                    assert!(!inert, "in both lists: {flags:?}");
                    for f in &positive {
                        assert!(s.spellings.contains(f), "{f} is not listed: {flags:?}");
                    }
                }
                None => assert!(inert, "in no list: {flags:?}"),
            }
        }
        assert!(seen > 50, "the help was not read: {seen}");
    }
}

/// Verifies: REQ-PROF-006/AC1
///
/// The table holds every spelling that the registry has for an optimization.
#[test]
fn the_table_holds_the_spellings_of_the_registry() {
    for spec in params::PARAMS {
        if spec.optimization.is_none() {
            continue;
        }
        let own = match spec.flag {
            params::FlagSpec::Env(name) => Some(name),
            // the off switch of a default-on feature turns nothing on
            params::FlagSpec::Flag(f) => Some(f).filter(|f| !f.starts_with("--no-")),
            params::FlagSpec::Variant(_) => None,
        };
        for flag in own.into_iter().chain(spec.aliases.iter().copied()) {
            let held = params::TURNS_ON
                .iter()
                .any(|s| s.param == spec.name && s.spellings.contains(&flag));
            assert!(held, "{}: {flag}", spec.name);
        }
    }
}
