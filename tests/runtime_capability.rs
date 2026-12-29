#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.7: capability discovery. `from_help` is pure and is tested against the committed help
//! captures; `probe` runs a real child process (a fake runtime or a shell script) with the
//! hermetic env. No test starts a real `llama-server`.
mod common;

use common::runtime_rig::fake_bin;
use lazyllama::config::{Env, parse_v2};
use lazyllama::runtime::capability::{
    CapabilitySet, KNOWN_CAPABILITIES, ProbeError, Provenance, from_help, probe, probe_api,
};
use lazyllama::runtime::env::{self, EffectiveEnv};
use lazyllama::runtime::resolved::resolve_args_with;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/runtimes");

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{rel}")).unwrap()
}

fn no_env() -> EffectiveEnv {
    env::build(&[], &BTreeMap::new(), &BTreeMap::new()).0
}

/// `(name, present)` of every capability a help text decides, in the order of the registry.
fn present_map(set: &CapabilitySet) -> BTreeMap<String, bool> {
    set.iter()
        .map(|(name, c)| (name.to_string(), c.present))
        .collect()
}

/// A temp dir that holds a copy of the fake runtime and its sidecar help and version files.
struct FakeDir {
    _dir: tempfile::TempDir, // held so the copy stays until the test ends
}

impl FakeDir {
    /// The fake binary copied to `<tmp>/<subdir>/llama-server`, printing `help` and `version`.
    fn new(subdir: &str, help: &str, version: &str) -> (Self, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join(subdir);
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("llama-server");
        std::fs::copy(fake_bin(), &bin).unwrap();
        std::fs::write(bin_dir.join("llama-server.help.txt"), help).unwrap();
        std::fs::write(bin_dir.join("llama-server.version.txt"), version).unwrap();
        (Self { _dir: dir }, bin)
    }
}

/// `probe`, retried while the kernel says "Text file busy" (ETXTBSY). A test writes a script or
/// copies the fake and runs it at once; another test thread that forks at that moment holds a
/// copy of the still-open write descriptor until its own `exec`, and `exec` of the new file
/// fails for that short time. The retry covers only a spawn that never ran the file, so it
/// proves nothing less: any other result, including a timeout, is returned as it is.
async fn probe_exec(
    bin: &Path,
    env: &EffectiveEnv,
    bench: Option<&Path>,
    trace: Option<&Path>,
) -> Result<CapabilitySet, ProbeError> {
    const ETXTBSY: i32 = 26;
    let mut tries = 0;
    loop {
        match probe(bin, env, bench, trace).await {
            Err(ProbeError::Spawn { source, .. })
                if source.raw_os_error() == Some(ETXTBSY) && tries < 100 =>
            {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => return other,
        }
    }
}

/// An executable shell script in a fresh temp dir.
fn script(body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("llama-server");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir, path)
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-004/AC1, REQ-RT-005/AC2
///
/// The exact set that the captured upstream `--help` decides: every capability that a help text
/// can decide is recorded, with provenance `probe:help` and the help line as evidence.
#[test]
fn upstream_fixture_parses_to_exact_set() {
    let help = fixture("upstream/8cef8201a/help.txt");
    let version = fixture("upstream/8cef8201a/version.txt");
    let set = from_help(&help, &version);

    let expected: BTreeMap<&str, bool> = BTreeMap::from([
        ("alias", true),
        ("api_key", true),
        ("async_cpu_split", false),
        ("cpu_moe", true),
        ("draft_model", true),
        ("embedding", true),
        ("jinja", true),
        ("metrics", true),
        ("moe_cache", false),
        ("moe_cache_profile", false),
        ("mtp", false), // `--spec-type` lists no `draft-mtp`
        ("native_router", true),
        ("no_autoload", true),
        ("override_tensor", true),
        ("rerank", true),
        ("turboquant_kv", false), // the type lists name no `turbo*` value
    ]);
    let got = present_map(&set);
    let got_ref: BTreeMap<&str, bool> = got.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    assert_eq!(got_ref, expected, "the exact capability set of 8cef8201a");

    let lines: Vec<&str> = help.lines().map(str::trim).collect();
    for (name, c) in set.iter() {
        assert_eq!(c.provenance, Provenance::ProbeHelp, "{name}");
        let ev = c.evidence.as_deref().unwrap_or("");
        assert!(!ev.is_empty(), "{name}: no evidence");
        if c.present {
            assert!(
                ev.split(" | ").all(|part| lines.contains(&part)),
                "{name}: evidence {ev:?} is not made of lines of the help text"
            );
        }
    }
    // The line that decided each flag capability, spelled as the build prints it.
    let ev = |n: &str| set.get(n).and_then(|c| c.evidence.clone()).unwrap();
    assert!(ev("cpu_moe").contains("--n-cpu-moe"));
    assert!(ev("no_autoload").contains("--no-models-autoload"));
    assert!(ev("override_tensor").contains("--override-tensor"));
    assert_eq!(set.build(), Some("9105 (8cef8201a)"));
}

/// Verifies: REQ-RT-005/AC2
///
/// The two hand-made help fixtures list the same flags except the two MoE placement flags, so
/// the two parsed sets differ in exactly `cpu_moe` and `override_tensor`.
#[test]
fn fake_a_and_fake_b_fixtures_differ_only_in_cpu_moe_and_override_tensor() {
    let a = from_help(&fixture("fake-a/help.txt"), &fixture("fake-a/version.txt"));
    let b = from_help(&fixture("fake-b/help.txt"), &fixture("fake-b/version.txt"));
    let (pa, pb) = (present_map(&a), present_map(&b));
    assert_eq!(pa.keys().collect::<Vec<_>>(), pb.keys().collect::<Vec<_>>());
    let differ: Vec<&String> = pa.keys().filter(|k| pa[*k] != pb[*k]).collect();
    assert_eq!(differ, ["cpu_moe", "override_tensor"]);
    assert!(pa["cpu_moe"] && pa["override_tensor"]);
    assert!(!pb["cpu_moe"] && !pb["override_tensor"]);
    // the flags that both list are present in both
    for name in [
        "native_router",
        "no_autoload",
        "jinja",
        "alias",
        "embedding",
        "rerank",
    ] {
        assert!(pa[name] && pb[name], "{name}");
    }
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-005/AC2
///
/// A help that does not list a mapped name decides the capability as absent, with the name it
/// looked for; only `capability_overrides` can set it then.
#[test]
fn an_unlisted_name_is_absent_until_an_override_sets_it() {
    let mut set = from_help("--jinja   use jinja\n", "");
    for name in ["async_cpu_split", "moe_cache", "moe_cache_profile", "mtp"] {
        let c = set.get(name).unwrap();
        assert!(!c.present, "{name} was detected");
        assert!(
            c.evidence.as_deref().unwrap().contains("lists no"),
            "{name}"
        );
    }
    set.apply_overrides(&BTreeMap::from([("mtp".to_string(), true)]))
        .unwrap();
    assert!(set.has("mtp"));
}

/// Verifies: REQ-RT-003/AC1
///
/// Only an option's own flag list counts: a flag named in a description, and a flag that only
/// contains the searched one, decide nothing. A flag that the build lists as removed is not
/// supported.
#[test]
fn only_live_option_lines_decide() {
    let help = "\
--models-preset-dir PATH               a longer flag
--models-max N                         works with --models-preset
--metrics-old                          not the flag
--draft, --draft-n, --draft-max N      the argument has been removed. use --spec-draft-n-max
";
    let set = from_help(help, "");
    assert!(
        !set.has("native_router"),
        "--models-preset only in a description"
    );
    assert!(!set.has("metrics"));
    assert!(
        !set.is_live("--draft-max"),
        "a removed argument is not supported"
    );
    assert!(set.is_removed("--draft-max"));
}

/// Verifies: REQ-RT-003/AC2
///
/// The runtime id and the binary path never influence the set: the same help text under paths
/// that suggest opposite builds gives the same set, and the set follows the help text.
#[tokio::test]
async fn id_and_path_never_change_the_set() {
    let with_moe = fixture("fake-a/help.txt");
    let without = fixture("fake-b/help.txt");
    let ver = fixture("fake-a/version.txt");
    let (_k1, codacus_with) = FakeDir::new("codacus-perf", &with_moe, &ver);
    let (_k2, upstream_with) = FakeDir::new("upstream", &with_moe, &ver);
    let (_k3, codacus_without) = FakeDir::new("codacus-perf", &without, &ver);

    let a = probe_exec(&codacus_with, &no_env(), None, None)
        .await
        .unwrap();
    let b = probe_exec(&upstream_with, &no_env(), None, None)
        .await
        .unwrap();
    let c = probe_exec(&codacus_without, &no_env(), None, None)
        .await
        .unwrap();
    assert_eq!(a, b, "same help, different path");
    assert!(a.has("cpu_moe"));
    assert!(
        !c.has("cpu_moe"),
        "a path named codacus does not add MoE flags"
    );
    // what the help decides is the pure parse of the same text; the probe adds only the
    // capabilities that a binary decides
    let pure = from_help(&with_moe, &ver);
    for (name, c) in pure.iter() {
        assert_eq!(a.get(name), Some(c), "{name}");
    }
    assert_eq!(a.build(), pure.build());
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-004/AC1
///
/// An override sets the value with provenance `override` and says which key decided it; a name
/// outside the registry is an error that names the key.
#[test]
fn override_has_provenance_override() {
    let mut set = from_help(&fixture("fake-b/help.txt"), "");
    assert!(!set.has("cpu_moe"));
    let overrides = BTreeMap::from([("cpu_moe".to_string(), true), ("jinja".to_string(), false)]);
    set.apply_overrides(&overrides).unwrap();
    let c = set.get("cpu_moe").unwrap();
    assert!(c.present);
    assert_eq!(c.provenance, Provenance::Override);
    assert!(
        c.evidence
            .as_deref()
            .unwrap()
            .contains("capability_overrides")
    );
    assert!(!set.has("jinja"), "an override can switch a capability off");
    assert_eq!(set.get("jinja").unwrap().provenance, Provenance::Override);

    let bad = BTreeMap::from([("cpu_moee".to_string(), true)]);
    let err = set.apply_overrides(&bad).unwrap_err();
    assert!(
        err.to_string().contains("capability_overrides.cpu_moee"),
        "{err}"
    );
}

/// Verifies: REQ-RT-003/AC1
///
/// The config loader rejects an override name that is not a capability, naming the key.
#[test]
fn config_rejects_unknown_override_name() {
    let text = |name: &str| {
        format!(
            "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\
             capability_overrides = {{ {name} = true }}\n"
        )
    };
    let env = |_: &str| None;
    let e: Env = &env;
    parse_v2(&text("cpu_moe"), Path::new("/cfg/config.toml"), e).unwrap();
    let err = parse_v2(&text("cpu_moee"), Path::new("/cfg/config.toml"), e).unwrap_err();
    assert_eq!(err.key, "runtimes.r.capability_overrides.cpu_moee");
}

/// Verifies: REQ-RT-004/AC1
///
/// Every Appendix C name, plus the helper roles, is a known capability name.
#[test]
fn known_names_cover_appendix_c() {
    let appendix_c = [
        "native_router",
        "no_autoload",
        "model_load_api",
        "metrics",
        "cpu_moe",
        "override_tensor",
        "jinja",
        "draft_model",
        "alias",
        "api_key",
        "moe_cache",
        "moe_cache_profile",
        "moe_trace",
        "mtp",
        "async_cpu_split",
        "turboquant_kv",
        "host_register_env",
        "expert_prefetch_env",
        "embedding",
        "rerank",
    ];
    let mut known = KNOWN_CAPABILITIES.to_vec();
    known.sort_unstable();
    let mut want = appendix_c.to_vec();
    want.sort_unstable();
    assert_eq!(known, want);
}

/// Verifies: REQ-RT-003/AC1
///
/// The trace executable decides `moe_trace` (provenance `probe:binary`), the env-name scan of
/// the server binary decides the env capabilities, and `--version` fills the build line.
#[tokio::test]
async fn probe_reads_version_trace_binary_and_env_names() {
    let help = fixture("fake-a/help.txt");
    let (_k, bin) = FakeDir::new("rt", &help, "version: 7 (abc1234)\nbuilt with cc\n");
    // A stand-in for a runtime that knows one env name: the name is in the file's bytes.
    let marked = bin.with_file_name("libggml-base.so");
    std::fs::write(&marked, b"\x7fELF....GGML_CUDA_REGISTER_HOST\0....").unwrap();
    let trace = bin.with_file_name("llama-moe-trace");
    std::fs::write(&trace, b"x").unwrap();
    std::fs::set_permissions(&trace, std::fs::Permissions::from_mode(0o755)).unwrap();

    let set = probe_exec(&bin, &no_env(), None, Some(&trace))
        .await
        .unwrap();
    assert_eq!(set.build(), Some("7 (abc1234)"));
    let t = set.get("moe_trace").unwrap();
    assert!(t.present);
    assert_eq!(t.provenance, Provenance::ProbeBinary);
    assert!(t.evidence.as_deref().unwrap().contains("llama-moe-trace"));
    assert!(set.has("host_register_env"));
    assert_eq!(
        set.get("host_register_env").unwrap().provenance,
        Provenance::ProbeBinary
    );
    assert!(!set.has("expert_prefetch_env"));
    assert!(set.get("expert_prefetch_env").unwrap().evidence.is_some());

    let none = probe_exec(&bin, &no_env(), None, None).await.unwrap();
    assert!(!none.has("moe_trace"));
    assert!(none.get("moe_trace").unwrap().evidence.is_some());
}

/// Verifies: REQ-RT-003/AC1
///
/// The probe runs the binary with the hermetic env: a variable that is not in the effective env
/// never reaches it.
#[tokio::test]
async fn probe_uses_the_hermetic_env() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    let (_k, bin) = script(&format!(
        "env > {}\necho '--models-preset P'; echo '--models-max N'",
        out.display()
    ));
    // SAFETY-free approach: the ambient variable is set on this process by the test harness
    // environment already (PATH), the effective env has only what is passed.
    let eff = env::build(
        &[],
        &BTreeMap::from([("LLAMA_ARG_THREADS".to_string(), "3".to_string())]),
        &BTreeMap::new(),
    )
    .0;
    probe_exec(&bin, &eff, None, None).await.unwrap();
    let seen = std::fs::read_to_string(&out).unwrap();
    let names: Vec<&str> = seen.lines().filter_map(|l| l.split('=').next()).collect();
    assert!(names.contains(&"LLAMA_ARG_THREADS"));
    assert!(
        !names.contains(&"PATH"),
        "PATH is not in the effective env: {names:?}"
    );
}

/// Verifies: REQ-RT-003/AC1
///
/// A binary that exits non-zero on `--help` is an error that carries its stderr.
#[tokio::test]
async fn failing_help_probe_reports_stderr() {
    let (_k, bin) = script("echo 'cannot start: bad driver' >&2\nexit 3");
    let err = probe_exec(&bin, &no_env(), None, None).await.unwrap_err();
    assert!(
        matches!(err, ProbeError::Exit { code: Some(3), .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("bad driver"), "{err}");
}

/// Kills the exact child it holds when dropped, so a failed assertion leaks nothing.
struct Bystander(std::process::Child);

impl Drop for Bystander {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn dead(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

/// Verifies: REQ-RT-003/AC1
///
/// A hanging `--help` ends within the start-up budget, the probe kills exactly the process it
/// started (a second process, started by the test, is untouched), and the error gives the reason.
#[tokio::test]
async fn hanging_help_probe_times_out_and_marks_runtime_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let (_k, bin) = script(&format!(
        "echo $$ > {}\nexec sleep 3600",
        pid_file.display()
    ));
    let mut bystander = Bystander(
        std::process::Command::new("sleep")
            .arg("3600")
            .spawn()
            .unwrap(),
    );

    let t0 = Instant::now();
    let err = probe_exec(&bin, &no_env(), None, None).await.unwrap_err();
    let took = t0.elapsed();
    assert!(matches!(err, ProbeError::Timeout { .. }), "{err:?}");
    assert!(
        took < Duration::from_millis(lazyllama::config::STARTUP_MS + 1_000),
        "the probe took {took:?}"
    );
    let reason = err.to_string();
    assert!(reason.contains("did not answer"), "{reason}");

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(dead(pid), "the probe left process {pid} behind");
    assert!(
        bystander.0.try_wait().unwrap().is_none(),
        "the bystander was signalled"
    );
}

/// Verifies: REQ-RT-003/AC1
///
/// No process of a hung probe outlives it: a script that starts a background child and waits
/// leaves neither the script nor its child behind (the probe ends the process group it created).
#[tokio::test]
async fn hanging_probe_leaves_no_child_of_the_probe_alive() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    let (_k, bin) = script(&format!(
        "echo $$ >> {p}\nsleep 3600 &\necho $! >> {p}\nwait",
        p = pids.display()
    ));
    let err = probe_exec(&bin, &no_env(), None, None).await.unwrap_err();
    assert!(matches!(err, ProbeError::Timeout { .. }), "{err:?}");
    let text = std::fs::read_to_string(&pids).unwrap();
    let all: Vec<u32> = text.lines().filter_map(|l| l.trim().parse().ok()).collect();
    assert_eq!(all.len(), 2, "script and its child recorded: {text:?}");
    let end = Instant::now() + Duration::from_secs(2);
    while all.iter().any(|p| !dead(*p)) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for pid in all {
        if !dead(pid) {
            // exact PID recorded by this test; clean up before failing
            let _ = std::process::Command::new("kill")
                .arg("-KILL")
                .arg(pid.to_string())
                .status();
            panic!("process {pid} of the probe outlived it");
        }
    }
}

/// Verifies: REQ-RT-003/AC1
///
/// The post-start API probe reads `/models` and `/metrics` of the running server.
#[tokio::test]
async fn api_probe_reads_models_and_metrics() {
    use fake_llama_server::{Scenario, spawn};
    let fake = spawn(Scenario::default().with_model("A", true)).await;
    let base = reqwest::Url::parse(&fake.base_url()).unwrap();
    let caps = probe_api(&base, None).await;
    let load = caps.get("model_load_api").unwrap();
    assert!(load.present);
    assert_eq!(load.provenance, Provenance::ProbeApi);
    assert!(load.evidence.as_deref().unwrap().contains("/models"));

    let mut set = from_help("--metrics   prometheus endpoint\n", "");
    set.merge_api(&caps);
    assert!(set.has("model_load_api"));
    assert!(
        set.has("metrics"),
        "the help flag stays when the API agrees"
    );

    // nothing listens: the API capabilities are absent with a reason, not guessed
    let dead = reqwest::Url::parse("http://127.0.0.1:1/").unwrap();
    let none = probe_api(&dead, None).await;
    let c = none.get("model_load_api").unwrap();
    assert!(!c.present);
    assert!(c.evidence.as_deref().is_some_and(|e| !e.is_empty()));
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-005/AC2
///
/// A profile that sets the draft length is written with the spelling that the probed help
/// lists. The captured help lists `--draft-max` only as a removed argument, so the argv and the
/// preset key use `--spec-draft-n-max`.
#[test]
fn rendered_argv_uses_the_probed_spelling_of_draft_max() {
    let help = fixture("upstream/8cef8201a/help.txt");
    let set = from_help(&help, &fixture("upstream/8cef8201a/version.txt"));
    assert!(set.is_live("--spec-draft-n-max"));
    assert!(!set.is_live("--draft-max"));

    let env = |_: &str| None;
    let e: Env = &env;
    let cfg = parse_v2(
        "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\
         [profiles.A]\nruntime = \"r\"\nmodel = \"/m/a.gguf\"\ndraft_model = \"/m/d.gguf\"\n\
         draft_max = 8\ndraft_min = 2\n",
        Path::new("/cfg/config.toml"),
        e,
    )
    .unwrap();
    let p = &cfg.profiles["A"];
    let args = resolve_args_with(p, &set).unwrap();
    let joined = args.args.join(" ");
    assert!(joined.contains("--spec-draft-n-max 8"), "{joined}");
    assert!(joined.contains("--spec-draft-n-min 2"), "{joined}");
    assert!(
        joined.contains("--model-draft /m/d.gguf"),
        "a live alias keeps its spelling: {joined}"
    );
    assert!(!joined.contains("--draft-max"), "{joined}");
    let keys: Vec<&str> = args.preset.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"spec-draft-n-max"), "{keys:?}");
    assert!(!keys.contains(&"draft-max"), "{keys:?}");
}

/// Verifies: REQ-RT-003/AC1
///
/// A flag that the build lists only as removed, with no live spelling, is refused by name.
#[test]
fn a_removed_flag_without_a_live_spelling_is_refused() {
    let set = from_help(
        "--draft-max N   the argument has been removed. use nothing\n",
        "",
    );
    let env = |_: &str| None;
    let e: Env = &env;
    let cfg = parse_v2(
        "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/bin/true\"\n\
         [profiles.A]\nruntime = \"r\"\nmodel = \"/m/a.gguf\"\ndraft_model = \"/m/d.gguf\"\ndraft_max = 8\n",
        Path::new("/cfg/config.toml"),
        e,
    )
    .unwrap();
    let err = resolve_args_with(&cfg.profiles["A"], &set).unwrap_err();
    assert!(err.to_string().contains("--draft-max"), "{err}");
}

/// Verifies: REQ-RT-003/AC1, REQ-RT-004/AC1
///
/// The TurboQuant KV types come from the type lists only: a description that names one decides
/// nothing, and an override can set the capability.
#[test]
fn turbo_kv_types_come_from_the_type_lists_only() {
    let help =
        "-ctk,  --cache-type-k TYPE   KV type, unlike turbo3\n   allowed values: f16, q8_0\n";
    let mut set = from_help(help, "");
    assert!(!set.get("turboquant_kv").unwrap().present);
    set.apply_overrides(&BTreeMap::from([("turboquant_kv".to_string(), true)]))
        .unwrap();
    assert!(set.has("turboquant_kv"));
    assert_eq!(
        set.get("turboquant_kv").unwrap().provenance,
        Provenance::Override
    );
}

const PROXY_CHILD: &str = "LAZYLLAMA_TEST_PROBE_CHILD";

/// Verifies: REQ-RT-003/AC1
///
/// A router answers `GET /metrics` without a model with 400 (captured): that says nothing
/// about metrics, so none is recorded and the reason is kept (INV-18).
#[tokio::test]
async fn a_metrics_answer_of_400_is_unknown_not_absent() {
    use fake_llama_server::{Fault, Scenario, spawn};
    let answer = include_str!("fixtures/captures/baseline/r0/metrics.txt");
    let fault = Fault::Status {
        code: 400,
        body: answer.to_string(),
    };
    let scenario = Scenario::default()
        .with_model("A", true)
        .with_fault("GET /metrics", fault);
    let fake = spawn(scenario).await;
    let caps = probe_api(&reqwest::Url::parse(&fake.base_url()).unwrap(), None).await;
    assert!(caps.get("metrics").is_none(), "{:?}", caps.get("metrics"));
    let why: Vec<(&str, &str)> = caps.unknown().collect();
    assert_eq!(why.len(), 1, "{why:?}");
    assert_eq!(why[0].0, "metrics");
    assert!(why[0].1.contains("400"), "{why:?}");
}

/// The probe fills a gap with what the API showed, and never a value the operator set.
#[test]
fn an_override_is_not_replaced_by_the_api_probe() {
    let fake = tokio::runtime::Runtime::new().unwrap();
    let caps = fake.block_on(async {
        use fake_llama_server::{Scenario, spawn};
        let f = spawn(Scenario::default().with_model("A", true)).await;
        probe_api(&reqwest::Url::parse(&f.base_url()).unwrap(), None).await
    });
    let mut set = from_help("", "");
    let off = [("model_load_api".to_string(), false)].into();
    set.apply_overrides(&off).unwrap();
    set.merge_api(&caps);
    assert!(!set.has("model_load_api"), "the override is kept");
}

/// The half of the proxy test that runs in a child process, whose environment names a proxy.
/// Without `PROXY_CHILD` set (a normal test run) it does nothing.
#[tokio::test]
async fn proxy_child_probes_the_api() {
    let Ok(base) = std::env::var(PROXY_CHILD) else {
        return;
    };
    let caps = probe_api(&reqwest::Url::parse(&base).unwrap(), None).await;
    let load = caps.get("model_load_api").unwrap();
    assert!(load.present, "{:?}", load.evidence);
}

/// Verifies: REQ-RT-003/AC1
///
/// A proxy that the environment names is not asked, so it cannot change what the probe of a
/// loopback runtime finds.
#[tokio::test]
async fn the_api_probe_does_not_go_through_a_configured_proxy() {
    use fake_llama_server::{Scenario, spawn};
    let fake = spawn(Scenario::default().with_model("A", true)).await;
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    tokio::spawn(async move {
        while let Ok((connection, _)) = proxy.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(connection);
        }
    });
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "proxy_child_probes_the_api", "--nocapture"])
        .env(PROXY_CHILD, fake.base_url())
        .env("HTTP_PROXY", &url)
        .env("http_proxy", &url)
        .env("ALL_PROXY", &url)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env_remove("REQUEST_METHOD")
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(60), child.output())
        .await
        .expect("the child never ended")
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let asked = hits.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(asked, 0, "the proxy was asked: {said}");
    assert!(out.status.success(), "{said}");
    // a child that ran no test would also ask no proxy
    assert!(said.contains("test result: ok. 1 passed"), "{said}");
}
