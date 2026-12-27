#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.13: the Codacus capability mappings, read from the committed captures of that build and of
//! upstream. No test starts a real `llama-server`: the daemon test runs the fake runtime, which
//! prints the captured help.
mod common;

use common::DaemonProc;
use common::daemon_proc::{ShortDir, free_port};
use common::runtime_rig::fake_bin;
use lazyllama::config::{Env, Profile, parse_v2};
use lazyllama::model::params::{self, OffValue, PARAMS, derive_baseline};
use lazyllama::runtime::capability::{CapabilitySet, from_help, probe};
use lazyllama::runtime::env;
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
    use lazyllama::config::RuntimeDef;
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
    let dir = ShortDir::new("cx");
    let scenario = dir.0.join("scenario.toml");
    std::fs::write(
        &scenario,
        "[[models]]\nid = \"C\"\n\n[[models]]\nid = \"U\"\n",
    )
    .unwrap();
    let q = |p: &Path| format!("{:?}", p.display().to_string());
    let runtime = |id: &str, help: PathBuf, version: PathBuf| {
        let rec = dir.0.join(format!("{id}.jsonl"));
        std::fs::write(&rec, "").unwrap();
        format!(
            "[runtimes.{id}]\ntype = \"llama.cpp\"\nserver = {}\nenv = {{ FAKE_SCENARIO = {}, \
             FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {} }}\n\n",
            q(fake_bin()),
            q(&scenario),
            q(&rec),
            q(&help),
            q(&version),
        )
    };
    let profile = |id: &str, rt: &str| {
        let model = dir.0.join(format!("{id}.gguf"));
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&[0u8; 28]);
        std::fs::write(&model, bytes).unwrap();
        format!(
            "[profiles.{id}]\nruntime = \"{rt}\"\nmodel = {}\nest_vram_gb = 0.1\n\
             est_ram_gb = 0.1\nmoe_cache_capacity = 8\n\n",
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
            path(&format!("{CODACUS}/llama-server.version.txt"))
        ),
        runtime(
            "up",
            path(&format!("{UPSTREAM}/help.txt")),
            path(&format!("{UPSTREAM}/version.txt"))
        ),
        profile("C", "cod"),
        profile("U", "up"),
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
