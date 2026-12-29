//! Config schema v2 (T4.1): parsing, semantic validation, profile files, availability.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)] // tests may unwrap: a panic is the failure signal
use lazyllama::config::{
    self, Channel, ConfigError, ConfigV2, HelperRole, KeyScope, SchemaVersion, availability,
    parse_v2, validate_v2,
};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

fn env(k: &str) -> Option<String> {
    (k == "HOME").then(|| "/h".to_string())
}

const BASE: &str = "schema_version = 2\n\n\
    [runtimes.rt]\ntype = \"llama.cpp\"\nserver = \"/opt/rt/llama-server\"\n\n\
    [profiles.A_STD]\nruntime = \"rt\"\nmodel = \"/m/a.gguf\"\n";

fn parse(text: &str) -> Result<ConfigV2, ConfigError> {
    parse_v2(text, Path::new("/cfg/config.toml"), &env)
}

fn with(extra: &str) -> String {
    format!("{BASE}\n{extra}\n")
}

fn write(dir: &Path, rel: &str, text: &str) -> PathBuf {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, text).unwrap();
    p
}

/// Verifies: REQ-CFG-005/AC3, REQ-CFG-008/AC1
#[test]
fn v2_example_parses_and_validates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config/config.toml");
    let l = config::load(Some(&path), &env).unwrap();
    assert_eq!(l.version, SchemaVersion::V2);
    assert_eq!(l.config.schema_version, 2);
    assert!(!l.config.runtimes.is_empty() && !l.config.profiles.is_empty());
    assert!(l.notes.iter().all(|n| !n.contains("deprecated")));
}

/// Verifies: REQ-CFG-005/AC2
#[test]
fn unsupported_schema_version_is_invalid() {
    let dir = tempfile::tempdir().unwrap();
    for v in ["3", "0", "99"] {
        let p = write(dir.path(), "c.toml", &format!("schema_version = {v}\n"));
        let e = config::load(Some(&p), &env).unwrap_err();
        assert_eq!(e.key, "schema_version", "version {v}: {e}");
        assert_eq!(e.found, v);
    }
}

/// Verifies: REQ-CFG-005/AC1
#[test]
fn v1_file_loads_with_deprecation_note() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(
        dir.path(),
        "c.toml",
        "port = 8181\ncontrol_port = 8800\nllama_server = \"/opt/ls\"\nreserve_vram_gb = 1.5\n\
         [profiles.m]\nmodel = \"a.gguf\"\nest_vram_gb = 2.0\n",
    );
    let l = config::load(Some(&p), &env).unwrap();
    assert_eq!(l.version, SchemaVersion::V1);
    assert!(
        l.notes.iter().any(|n| n.contains("deprecated")),
        "{:?}",
        l.notes
    );
    let c = &l.config;
    assert_eq!((c.upstream.port, c.daemon.port), (8181, 8800));
    assert_eq!(c.daemon.default_runtime.as_deref(), Some("default"));
    assert_eq!(c.runtimes["default"].server, PathBuf::from("/opt/ls"));
    assert_eq!(c.runtimes["default"].kind, "llama.cpp");
    assert_eq!(c.profiles["m"].runtime, "default");
    assert_eq!(c.profiles["m"].est_vram_gb, Some(2.0));
    assert_eq!(c.oracle.reserve_vram_gb, Some(1.5));
    assert!(!c.security.require_auth, "a v1 file keeps v1 auth behavior");
}

/// Verifies: REQ-SEC-003/AC4
#[test]
fn v1_literal_control_token_still_resolves() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "c.toml", "control_token = \"lit\"\n");
    let l = config::load(Some(&p), &env).unwrap();
    let mut notes = Vec::new();
    let t = config::resolve_control_token_v2(&l.config, &p, &env, &mut notes).unwrap();
    assert_eq!(t.as_deref(), Some("lit"));
    assert!(notes.iter().any(|n| n.contains("deprecated")));
}

/// Verifies: REQ-CFG-009/AC1, REQ-CFG-009/AC2
#[test]
fn profile_ids_follow_pattern_and_case_insensitive_uniqueness() {
    parse(&with(
        "[profiles.B2]\nruntime = \"rt\"\nmodel = \"/m/b.gguf\"",
    ))
    .unwrap();
    let e = parse(&with(
        "[profiles.\"a b\"]\nruntime = \"rt\"\nmodel = \"/m/b.gguf\"",
    ))
    .unwrap_err();
    assert!(e.key.contains("a b"), "{e}");
    let long = "x".repeat(65);
    let e = parse(&with(&format!(
        "[profiles.{long}]\nruntime = \"rt\"\nmodel = \"/m\""
    )))
    .unwrap_err();
    assert!(e.key.contains(&long), "{e}");
    // case-insensitive duplicate, both inline
    let e = parse(&with(
        "[profiles.a_std]\nruntime = \"rt\"\nmodel = \"/m/b.gguf\"",
    ))
    .unwrap_err();
    assert!(
        e.found.contains("A_STD") && e.found.contains("a_std"),
        "{e}"
    );

    // inline `B` + file profiles/b.toml: the error names both locations
    let dir = tempfile::tempdir().unwrap();
    let text = with("[profiles.B]\nruntime = \"rt\"\nmodel = \"/m/b.gguf\"");
    let p = write(dir.path(), "config.toml", &text);
    write(
        dir.path(),
        "profiles/b.toml",
        "runtime = \"rt\"\nmodel = \"/m/c.gguf\"\n",
    );
    let e = config::load(Some(&p), &env).unwrap_err();
    assert!(e.found.contains("[profiles.B]"), "{e}");
    assert!(e.found.contains("profiles/b.toml"), "{e}");
}

/// Verifies: REQ-CFG-009/AC1
#[test]
fn profiles_load_from_files_next_to_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = write(dir.path(), "config.toml", BASE);
    write(
        dir.path(),
        "profiles/Fast.toml",
        "runtime = \"rt\"\nmodel = \"/m/f.gguf\"\nctx_size = 2048\n",
    );
    write(dir.path(), "profiles/notes.txt", "ignored\n");
    let l = config::load(Some(&p), &env).unwrap();
    let f = &l.config.profiles["Fast"];
    assert_eq!(f.model, PathBuf::from("/m/f.gguf"));
    assert_eq!(f.params["ctx_size"].as_integer(), Some(2048));
    assert!(l.config.profiles.contains_key("A_STD"));

    write(dir.path(), "profiles/Bad.toml", "runtime = \"rt\"\n");
    let e = config::load(Some(&p), &env).unwrap_err();
    assert!(e.file.ends_with("profiles/Bad.toml"), "{e}");
}

/// Verifies: REQ-CFG-006/AC1, REQ-SEC-002/AC2, REQ-RT-002/AC1
#[test]
fn semantic_errors_fail() {
    let bad: &[(&str, &str)] = &[
        (
            "[profiles.X]\nruntime = \"nope\"\nmodel = \"/m\"",
            "profiles.X.runtime",
        ),
        ("[daemon]\nport = 0", "daemon.port"),
        ("[upstream]\nport = 0", "upstream.port"),
        ("[daemon]\nport = 8080", "daemon.port"),
        (
            "[daemon]\ndefault_runtime = \"nope\"",
            "daemon.default_runtime",
        ),
        (
            "[daemon]\npreload_profile = \"nope\"",
            "daemon.preload_profile",
        ),
        (
            "[daemon]\nruntime_process_mode = \"sideways\"",
            "runtime_process_mode",
        ),
        ("[scheduler]\nmode = \"x\"", "scheduler"),
        ("[remote]\nmode = \"tailscale\"", "remote"),
        ("[telemetry]\ngpu_provider = \"x\"", "telemetry"),
        ("[oracle]\nreserve_ram_gb = -1.0", "oracle.reserve_ram_gb"),
    ];
    for (extra, key) in bad {
        let e = parse(&with(extra)).unwrap_err();
        assert!(e.key.contains(key), "{extra}: key {:?} in {e}", e.key);
    }
    let e = parse(&BASE.replace("\"llama.cpp\"", "\"vllm\"")).unwrap_err();
    assert_eq!(e.key, "runtimes.rt.type");
    // an unknown key keeps the file:line:col diagnostic
    let e = parse(&with("[daemon]\nprot = 1")).unwrap_err();
    assert!(e.line.is_some() && e.col.is_some(), "{e}");
    // auth off with only loopback listeners is valid
    let c = parse(&with("[security]\nrequire_auth = false")).unwrap();
    assert!(!c.security.require_auth);
    validate_v2(&c, Path::new("/cfg/config.toml")).unwrap();
}

/// Verifies: REQ-SEC-002/AC1
#[test]
fn require_auth_defaults_true_in_v2() {
    assert!(parse(BASE).unwrap().security.require_auth);
    assert!(ConfigV2::default().security.require_auth);
}

/// Verifies: REQ-SEC-003/AC3
#[test]
fn literal_secret_in_v2_is_invalid() {
    for extra in [
        "[security]\ncontrol_token = \"x\"",
        "[security]\nclient_key = \"x\"",
        "[upstream]\napi_key = \"x\"",
        "[[security.keys]]\nlabel = \"a\"\nscope = \"admin\"\nkey = \"x\"",
    ] {
        let e = parse(&with(extra)).unwrap_err();
        assert!(e.line.is_some(), "{extra}: {e}");
        assert!(!e.to_string().contains("= \"x\""), "no value echoed: {e}");
    }
    let c = parse(&with("[security]\ncontrol_token_env = \"LL_TOK\"")).unwrap();
    assert_eq!(c.security.control_token_env.as_deref(), Some("LL_TOK"));
}

/// Verifies: REQ-SEC-014/AC1
#[test]
fn labeled_keys_parse() {
    let c = parse(&with(
        "[[security.keys]]\nlabel = \"opencode\"\nscope = \"inference\"\nenv = \"K1\"\n\n\
         [[security.keys]]\nlabel = \"ops\"\nscope = \"admin\"\nfile = \"~/k2\"",
    ))
    .unwrap();
    let k = &c.security.keys;
    assert_eq!(
        (k[0].label.as_str(), k[0].scope),
        ("opencode", KeyScope::Inference)
    );
    assert_eq!(k[0].env.as_deref(), Some("K1"));
    assert_eq!(k[1].scope, KeyScope::Admin);
    assert_eq!(k[1].file.as_deref(), Some("/h/k2"), "key file paths expand");
    // a bad scope, a missing source, a duplicate label
    assert!(
        parse(&with(
            "[[security.keys]]\nlabel = \"a\"\nscope = \"root\"\nenv = \"K\""
        ))
        .is_err()
    );
    assert!(parse(&with("[[security.keys]]\nlabel = \"a\"\nscope = \"admin\"")).is_err());
    let dup = "[[security.keys]]\nlabel = \"a\"\nscope = \"admin\"\nenv = \"K\"\n";
    assert!(parse(&with(&format!("{dup}{dup}"))).is_err());
}

/// Verifies: REQ-CFG-006/AC2, REQ-PROF-010/AC1
#[test]
fn missing_binary_or_model_marks_unavailable_not_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let exe = write(d, "ls", "#!/bin/sh\n");
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let plain = write(d, "plain", "x");
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
    let good = write(d, "good.gguf", "GGUF\x03\0\0\0rest");
    let bad = write(d, "bad.gguf", "NOPE1234");
    let short = write(d, "short.gguf", "GG");
    let q = |p: &Path| format!("\"{}\"", p.display());
    let text = format!(
        "schema_version = 2\n[runtimes.ok]\ntype=\"llama.cpp\"\nserver={}\n\
         [runtimes.noexec]\ntype=\"llama.cpp\"\nserver={}\n\
         [runtimes.gone]\ntype=\"llama.cpp\"\nserver=\"{}/missing\"\n\
         [profiles.good]\nruntime=\"ok\"\nmodel={}\n\
         [profiles.badmagic]\nruntime=\"ok\"\nmodel={}\n\
         [profiles.short]\nruntime=\"ok\"\nmodel={}\n\
         [profiles.gone]\nruntime=\"ok\"\nmodel=\"{}/missing.gguf\"\n",
        q(&exe),
        q(&plain),
        d.display(),
        q(&good),
        q(&bad),
        q(&short),
        d.display()
    );
    let c = parse(&text).unwrap(); // not a config error
    let a = availability(&c);
    assert!(a.runtimes["ok"].is_ok());
    for id in ["noexec", "gone"] {
        assert_eq!(
            a.runtimes[id].as_ref().unwrap_err().code,
            "RUNTIME_NOT_FOUND",
            "{id}"
        );
    }
    assert!(a.profiles["good"].is_ok());
    for id in ["badmagic", "short", "gone"] {
        let u = a.profiles[id].as_ref().unwrap_err();
        assert_eq!(u.code, "MODEL_NOT_FOUND", "{id}");
        assert!(!u.reason.is_empty());
    }
}

/// Verifies: REQ-CFG-014/AC1, REQ-CFG-014/AC2
#[test]
fn helper_rules() {
    let h = |id: &str, role: &str, port: u16| {
        format!(
            "[helpers.{id}]\nrole = \"{role}\"\nruntime = \"rt\"\nmodel = \"/m/e.gguf\"\nport = {port}\n"
        )
    };
    let c = parse(&with(&format!(
        "{}\n{}",
        h("embed", "embedding", 8091),
        "[helpers.rr]\nrole = \"rerank\"\nruntime = \"rt\"\nmodel = \"/m/r.gguf\"\nport = 8092\n\
         threads = 4\nctx_size = 512\nprocess_env = { X = \"1\" }"
    )))
    .unwrap();
    assert_eq!(c.helpers["embed"].role, HelperRole::Embedding);
    let rr = &c.helpers["rr"];
    assert_eq!(
        (rr.role, rr.port, rr.threads, rr.ctx_size),
        (HelperRole::Rerank, 8092, Some(4), Some(512))
    );
    assert_eq!(rr.process_env["X"], "1");
    let bad = [
        h("a_std", "embedding", 8091), // equals a profile id, ignoring case
        format!("{}{}", h("e1", "embedding", 8091), h("E1", "rerank", 8092)), // equal helper ids
        format!("{}{}", h("e1", "embedding", 8091), h("e2", "rerank", 8091)), // same port
        h("e1", "embedding", 8080),    // upstream port
        h("e1", "embedding", 8765),    // control port
        h("e1", "embedding", 0),
        h("e1", "chat", 8091), // unknown role
        h("bad id", "embedding", 8091),
        h("e1", "embedding", 8091).replace("runtime = \"rt\"", "runtime = \"zz\""),
    ];
    for b in bad {
        assert!(parse(&with(&b)).is_err(), "should be invalid:\n{b}");
    }
    // a missing model file is unavailable, not invalid
    let a = availability(&c);
    assert_eq!(
        a.helpers["embed"].as_ref().unwrap_err().code,
        "MODEL_NOT_FOUND"
    );
}

/// Verifies: REQ-CFG-014/AC2
///
/// There is no key for a bind address, so a helper cannot be put on a non-loopback one.
#[test]
fn a_helper_has_no_bind_address() {
    for key in ["host", "bind", "listen"] {
        let text = format!(
            "[helpers.e1]\nrole = \"embedding\"\nruntime = \"rt\"\nmodel = \"/m/e.gguf\"\n\
             port = 8091\n{key} = \"0.0.0.0\""
        );
        let e = parse(&with(&text)).unwrap_err().to_string();
        assert!(e.contains(key), "{e}");
    }
}

/// Verifies: REQ-PROF-008/AC1
#[test]
fn fallback_profile_accepted() {
    let c = parse(&with("[daemon]\nfallback_profile = \"A_STD\"")).unwrap();
    assert_eq!(c.daemon.fallback_profile.as_deref(), Some("A_STD"));
    assert!(parse(&with("[daemon]\nfallback_profile = \"nope\"")).is_err());
}

/// Verifies: REQ-REM-001/AC1
#[test]
fn default_binds() {
    let c = parse("schema_version = 2\n").unwrap();
    assert_eq!((c.daemon.port, c.upstream.port), (8765, 8080));
    assert_eq!(ConfigV2::default().daemon.port, 8765);
    let c = parse(&with("[daemon]\nport = 9000\n[upstream]\nport = 9001")).unwrap();
    assert_eq!((c.daemon.port, c.upstream.port), (9000, 9001));
}

/// Verifies: REQ-PROF-001/AC1, REQ-RT-002/AC1
#[test]
fn profile_schema_fields() {
    let c = parse(&with(
        "[profiles.Full]\nruntime = \"rt\"\nmodel = \"~/m/full.gguf\"\nctx_size = 4096\nn_cpu_moe = 3\n\
         flash_attention = \"on\"\nextra_args = [\"--x\", \"1\"]\nprocess_env = { A = \"b\" }\n\
         serve = false\ndescription = \"d\"\ntags = [\"t1\", \"t2\"]\nest_vram_gb = 9.5\nest_ram_gb = 3.0\n\n\
         [runtimes.full]\ntype = \"llama.cpp\"\nserver = \"/r/ls\"\nbench = \"/r/bench\"\n\
         moe_trace = \"/r/trace\"\nroot = \"/r\"\nbranch = \"perf\"\nrepository = \"https://x/y\"\n\
         channel = \"testing\"\nenv = { E = \"1\" }\ncapability_overrides = { moe_trace = true }",
    ))
    .unwrap();
    let p = &c.profiles["Full"];
    assert_eq!(p.model, PathBuf::from("/h/m/full.gguf"));
    assert_eq!(p.params["ctx_size"].as_integer(), Some(4096));
    assert_eq!(p.params["flash_attention"].as_str(), Some("on"));
    assert_eq!(p.params.len(), 3);
    assert_eq!(p.extra_args, ["--x", "1"]);
    assert_eq!(p.process_env["A"], "b");
    assert!(!p.serve);
    assert_eq!(p.description.as_deref(), Some("d"));
    assert_eq!(p.tags, ["t1", "t2"]);
    assert_eq!((p.est_vram_gb, p.est_ram_gb), (Some(9.5), Some(3.0)));
    assert!(c.profiles["A_STD"].serve, "serve defaults to true");
    let r = &c.runtimes["full"];
    assert_eq!(r.channel, Channel::Testing);
    assert_eq!(c.runtimes["rt"].channel, Channel::Stable);
    assert_eq!(r.bench, Some(PathBuf::from("/r/bench")));
    assert_eq!(r.moe_trace, Some(PathBuf::from("/r/trace")));
    assert_eq!(r.root, Some(PathBuf::from("/r")));
    assert_eq!(r.branch.as_deref(), Some("perf"));
    assert_eq!(r.repository.as_deref(), Some("https://x/y"));
    assert_eq!(r.env["E"], "1");
    assert!(r.capability_overrides["moe_trace"]);
    // a missing required key is invalid
    assert!(parse(&with("[profiles.Z]\nruntime = \"rt\"")).is_err());
}

/// Verifies: REQ-CFG-007/AC2
#[test]
fn undefined_variable_in_a_v2_path_is_invalid() {
    let e = parse(&with("[storage]\ndata_dir = \"$NOPE/d\"")).unwrap_err();
    assert_eq!(e.key, "storage.data_dir");
    assert_eq!(e.found, "undefined variable NOPE");
}

/// Verifies: REQ-CFG-013/AC1, REQ-CFG-005/AC3
#[test]
fn config_check_accepts_the_v2_example_and_prints_it() {
    let home = tempfile::tempdir().unwrap();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config/config.toml");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .args(["config", "check", "--config"])
        .arg(&path)
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("schema_version = 2") && text.contains("[runtimes.main]"),
        "{text}"
    );
}

/// Verifies: REQ-CFG-014/AC2
#[test]
fn helper_clash_with_a_file_profile_names_both_real_locations() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        "{BASE}\n[helpers.embed]\nrole = \"embedding\"\nruntime = \"rt\"\nmodel = \"/m/e.gguf\"\nport = 8091\n"
    );
    let p = write(dir.path(), "config.toml", &text);
    write(
        dir.path(),
        "profiles/Embed.toml",
        "runtime = \"rt\"\nmodel = \"/m/c.gguf\"\n",
    );
    let e = config::load(Some(&p), &env).unwrap_err();
    assert!(e.found.contains("profiles/Embed.toml"), "{e}");
    assert!(e.found.contains("[helpers.embed]"), "{e}");
    assert!(!e.found.contains("config.toml [profiles.Embed]"), "{e}");
}

/// Verifies: REQ-PROF-001/AC1
#[test]
fn unknown_profile_param_is_invalid() {
    let e = parse(&format!("{BASE}ctx_sise = 4096\n")).unwrap_err();
    assert_eq!(e.key, "profiles.A_STD.ctx_sise", "{e}");
    assert!(e.expected.contains("registry"), "{e}");
    // A key from the registry is accepted.
    assert!(parse(&format!("{BASE}ctx_size = 4096\nn_cpu_moe = 3\n")).is_ok());
}

/// Verifies: REQ-PROF-001/AC1
#[test]
fn wrong_param_type_is_invalid() {
    for (line, key) in [
        ("ctx_size = \"big\"", "ctx_size"),
        ("ctx_size = -5", "ctx_size"),
        ("mlock = 1", "mlock"),
        ("rope_freq_base = \"x\"", "rope_freq_base"),
        ("cache_type_k = 8", "cache_type_k"),
        ("draft_model = 3", "draft_model"),
        ("override_tensor = \"a=b\"", "override_tensor"),
    ] {
        let e = parse(&format!("{BASE}{line}\n")).unwrap_err();
        assert_eq!(e.key, format!("profiles.A_STD.{key}"), "{line}: {e}");
    }
    assert!(parse(&format!("{BASE}rope_freq_base = 10000\nmlock = true\n")).is_ok());
}

/// Verifies: REQ-PROF-001/AC1
#[test]
fn registry_flag_in_extra_args_is_invalid() {
    for (args, flag, param) in [
        (
            "[\"--cache-type-k\", \"q8_0\"]",
            "--cache-type-k",
            "cache_type_k",
        ),
        (
            "[\"--moe-cache-slots=8\"]",
            "--moe-cache-slots",
            "moe_cache_capacity",
        ),
        ("[\"--x\", \"-ngl\", \"9\"]", "-ngl", "ngl"),
    ] {
        let e = parse(&format!("{BASE}extra_args = {args}\n")).unwrap_err();
        assert_eq!(e.key, "profiles.A_STD.extra_args", "{e}");
        assert_eq!(e.found, flag, "{e}");
        assert!(e.expected.contains(param), "{e}");
    }
}

/// Verifies: REQ-PROF-001/AC1
#[test]
fn non_registry_extra_args_still_valid() {
    assert!(
        parse(&format!(
            "{BASE}extra_args = [\"--some-unknown-flag\", \"1\"]\n"
        ))
        .is_ok()
    );
    // The off switch of a default-on feature is what the baseline writes, so it stays valid.
    assert!(parse(&format!("{BASE}extra_args = [\"--no-sched-async-cpu\"]\n")).is_ok());
}

/// Verifies: REQ-PROF-001/AC1
#[test]
fn upstream_spellings_of_registry_flags_are_invalid() {
    // Spellings from the upstream argument table, written here and not read from the registry.
    for (arg, param) in [
        ("-ctk", "cache_type_k"),
        ("-ctv", "cache_type_v"),
        ("-md", "draft_model"),
        ("--spec-draft-model", "draft_model"),
        ("--draft-n", "draft_max"),
        ("--draft", "draft_max"),
        ("--spec-draft-n-max", "draft_max"),
        ("--draft-n-min", "draft_min"),
        ("--spec-draft-n-min", "draft_min"),
        ("-c", "ctx_size"),
        ("--gpu-layers", "ngl"),
        ("-b", "batch"),
        ("-ub", "ubatch"),
        ("-t", "threads"),
        ("-tb", "threads_batch"),
        ("-np", "parallel"),
        ("-fa", "flash_attention"),
        ("-ot", "override_tensor"),
        ("-cb", "cont_batching"),
        ("--no-cont-batching", "cont_batching"),
        ("--no-context-shift", "ctx_shift"),
        ("--no-jinja", "jinja"),
        ("--mmap", "no_mmap"),
    ] {
        let e = parse(&format!("{BASE}extra_args = [\"{arg}\", \"1\"]\n")).unwrap_err();
        assert_eq!(e.found, arg, "{e}");
        assert!(e.expected.contains(param), "{arg}: {e}");
    }
}

/// The two estimates are compared against the free memory: a NaN, an infinity or a negative
/// number would refuse every load or let every load pass.
///
/// Verifies: REQ-CFG-003/AC2
#[test]
fn an_estimate_that_is_not_a_number_of_zero_or_more_is_refused_where_it_stands() {
    for key in ["est_vram_gb", "est_ram_gb"] {
        for bad in ["nan", "inf", "-inf", "-1.0", "-1"] {
            let e = parse(&format!("{BASE}{key} = {bad}\n")).unwrap_err();
            assert_eq!(e.key, format!("profiles.A_STD.{key}"), "{bad}: {e}");
            assert_eq!(e.expected, "a number of 0 or more", "{bad}: {e}");
            assert!(e.line.is_some() && e.col.is_some(), "{bad}: {e}");
        }
        for good in ["0", "0.0", "7.5", "12"] {
            parse(&format!("{BASE}{key} = {good}\n")).unwrap();
        }
    }
    // a v1 file and a profile file say the same
    let v1 = "[profiles.p]\nmodel = \"m.gguf\"\nest_vram_gb = -1.0\n";
    let e = config::parse(v1, Path::new("/cfg/config.toml"), &env).unwrap_err();
    assert_eq!(
        (e.line, e.key.as_str()),
        (Some(3), "profiles.p.est_vram_gb"),
        "{e}"
    );
    let d = tempfile::tempdir().unwrap();
    let main = write(d.path(), "config.toml", BASE);
    write(
        d.path(),
        "profiles/x.toml",
        "runtime = \"rt\"\nmodel = \"/m/x.gguf\"\nest_ram_gb = nan\n",
    );
    let e = config::load(Some(&main), &env).unwrap_err();
    assert!(e.file.ends_with("profiles/x.toml"), "{e}");
    assert_eq!((e.line, e.key.as_str()), (Some(3), "est_ram_gb"), "{e}");
}

/// A secret with a value of the wrong type is named by its key and type only, whatever the case
/// of the name (INV-16).
#[test]
fn a_secret_named_value_is_not_echoed_in_any_case() {
    for name in [
        "HF_TOKEN",
        "API_KEY",
        "DB_PASSWORD",
        "Client_Secret",
        "BEARER",
    ] {
        let text = with(&format!("[runtimes.rt.env]\n{name} = 987654321"));
        let e = parse(&text).unwrap_err();
        assert!(e.key.ends_with(name), "{e}");
        assert!(!e.to_string().contains("987654321"), "{e}");
        assert!(e.found.contains("integer"), "{e}");
    }
    // an env table is a place of secrets, whatever the name
    let e = parse(&with("[runtimes.rt.env]\nTHREADS = 987654321")).unwrap_err();
    assert_eq!(e.found, "integer (value not shown)", "{e}");
}

/// A FIFO with no writer is refused at once: the open does not wait for one.
#[test]
fn a_fifo_as_a_key_file_is_refused_without_waiting() {
    let d = tempfile::tempdir().unwrap();
    let fifo = d.path().join("key");
    let made = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let cfg = parse(&with(&format!(
        "[[security.keys]]\nlabel = \"k\"\nscope = \"inference\"\nfile = {:?}",
        fifo.display().to_string()
    )))
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tx.send(config::resolve_keys(
            &cfg,
            Path::new("/cfg/config.toml"),
            &env,
        ))
    });
    let e = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the open of the FIFO waited for a writer")
        .unwrap_err();
    assert!(e.found.contains("not a regular file"), "{e}");
}

// ───────────────────── literal secrets ─────────────────────

const PLANTED: &str = "sk-PLANTED9";

/// A config whose `table` (of the runtime, of the profile or of a helper) is `line`.
fn with_table(table: &str, line: &str) -> String {
    match table {
        "extra_args" => format!("{BASE}extra_args = {line}\n"),
        "process_env" => format!("{BASE}process_env = {line}\n"),
        "env" | "preset_globals" => BASE.replace(
            "llama-server\"\n",
            &format!("llama-server\"\n{table} = {line}\n"),
        ),
        _ => format!(
            "{BASE}\n[helpers.h]\nrole = \"embedding\"\nruntime = \"rt\"\nmodel = \"/m/e.gguf\"\n\
             port = 8090\nprocess_env = {line}\n"
        ),
    }
}

/// A table, its line (`#` stands for the secret), the key and the name that the error gives.
const PLANTED_LINES: &[(&str, &str, &str, &str)] = &[
    (
        "extra_args",
        r##"["--api-key", "#"]"##,
        "extra_args",
        "--api-key",
    ),
    (
        "extra_args",
        r##"["--hf-token=#"]"##,
        "extra_args",
        "--hf-token",
    ),
    ("extra_args", r##"["-hft", "#"]"##, "extra_args", "-hft"),
    ("extra_args", r##"["-hft#"]"##, "extra_args", "entry 1"),
    (
        "extra_args",
        r##"["--verbose", "--hf-token:#"]"##,
        "extra_args",
        "entry 2",
    ),
    (
        "extra_args",
        r##"['--api-key"#']"##,
        "extra_args",
        "entry 1",
    ),
    (
        "extra_args",
        r##"["--api-key=", "#"]"##,
        "extra_args",
        "entry 2",
    ),
    (
        "extra_args",
        r##"["--alias=x --api-key #"]"##,
        "extra_args",
        "--api-key",
    ),
    (
        "extra_args",
        r##"["--ui-mcp-proxy-header", "Authorization: Bearer #"]"##,
        "extra_args",
        "--ui-mcp-proxy-header",
    ),
    // quotes around a flag do not hide it
    (
        "extra_args",
        r##"['--verbose "--api-key" #']"##,
        "extra_args",
        "--api-key",
    ),
    (
        "extra_args",
        r##"["--alias=x '--api-key=#'"]"##,
        "extra_args",
        "--api-key",
    ),
    (
        "extra_args",
        r##"['"--api-key"', "#"]"##,
        "extra_args",
        "--api-key",
    ),
    ("extra_args", r##"["--api-key#"]"##, "extra_args", "entry 1"),
    (
        "env",
        r##"{ HF_TOKEN = "#" }"##,
        "runtimes.rt.env.HF_TOKEN",
        "HF_TOKEN",
    ),
    (
        "env",
        r##"{ https_proxy = "http://u:#@h:3128" }"##,
        "runtimes.rt.env.https_proxy",
        "https_proxy",
    ),
    (
        "process_env",
        r##"{ LLAMA_API_KEY = "#" }"##,
        "profiles.A_STD.process_env.LLAMA_API_KEY",
        "LLAMA_API_KEY",
    ),
    (
        "preset_globals",
        r##"{ api-key = "#" }"##,
        "runtimes.rt.preset_globals.api-key",
        "api-key",
    ),
    (
        "env",
        r##"{ MY_API_KEY = "#" }"##,
        "runtimes.rt.env.MY_API_KEY",
        "MY_API_KEY",
    ),
    (
        "env",
        r##"{ CLIENT_SECRET = "#" }"##,
        "runtimes.rt.env.CLIENT_SECRET",
        "CLIENT_SECRET",
    ),
    (
        "env",
        r##"{ PGPASSWORD = "#" }"##,
        "runtimes.rt.env.PGPASSWORD",
        "PGPASSWORD",
    ),
    // a flag that nothing confirms is named by its place alone: it can hold the value
    (
        "extra_args",
        r##"["--mytoken-#", "x"]"##,
        "extra_args",
        "entry 1",
    ),
    (
        "helper",
        r##"{ HF_TOKEN = "#" }"##,
        "helpers.h.process_env.HF_TOKEN",
        "HF_TOKEN",
    ),
];

/// Verifies: REQ-SEC-003/AC3
#[test]
fn a_literal_secret_of_a_runtime_table_is_invalid() {
    let arg = |a: &str| a.replace('#', PLANTED);
    for &(table, line, key, named) in PLANTED_LINES {
        let e = parse(&with_table(table, &arg(line)));
        let e = e.map(drop).expect_err(line);
        assert!(e.key.contains(key), "{line}: {e}");
        let said = e.to_string();
        assert!(
            said.contains(named) && !said.contains(PLANTED),
            "{line}: {said}"
        );
        assert!(
            said.contains("its own API key") && said.contains("key file"),
            "{said}"
        );
    }
}

/// Verifies: REQ-SEC-003/AC3
///
/// A word of a name that ends in a credential word, with or without digits behind it.
#[test]
fn a_credential_word_inside_a_name_counts() {
    for name in [
        "TS_AUTHKEY",
        "OPENAIKEY",
        "MASTERKEY",
        "API_KEY2",
        "HF_TOKEN2",
        "DBPASSWORD1",
        "SECRETKEYBASE",
    ] {
        for table in ["env", "preset_globals"] {
            let line = format!("{{ {name} = \"{PLANTED}\" }}");
            let e = parse(&with_table(table, &line)).map(drop).expect_err(name);
            assert!(!e.to_string().contains(PLANTED), "{e}");
        }
    }
}

/// Verifies: REQ-SEC-003/AC3
///
/// A credential made of digits is a credential.
#[test]
fn a_number_as_a_credential_is_a_literal_secret() {
    for (table, line) in [
        ("env", r#"{ LLAMA_API_KEY = "12345678" }"#),
        ("process_env", r#"{ HF_TOKEN = "42" }"#),
        ("preset_globals", r#"{ api-key = "12345678" }"#),
        ("extra_args", r#"["--api-key", "12345678"]"#),
        ("extra_args", r#"["--hf-token=1.5e3"]"#),
        (
            "extra_args",
            r#"["--model-url", "https://h/m.gguf?token=12345678"]"#,
        ),
    ] {
        let e = parse(&with_table(table, line)).map(drop).expect_err(line);
        let said = format!("{e} {e:?}");
        assert!(
            !said.contains("12345678") && !said.contains("1.5e3"),
            "{line}: {said}"
        );
    }
}

/// Verifies: REQ-SEC-003/AC3
///
/// A plural name holds credentials when its value is text.
#[test]
fn a_plural_credential_name_with_a_text_is_a_literal_secret() {
    for (table, name) in [
        ("preset_globals", "hf-tokens"),
        ("preset_globals", "api-tokens"),
        ("env", "API_KEYS"),
        ("env", "CLIENT_SECRETS"),
        ("env", "DB_PASSWORDS"),
        ("env", "MAX_TOKENS"),
        ("env", "LLAMA_ARG_AUTH_TOKENS"),
    ] {
        let line = format!("{{ {name} = \"{PLANTED}\" }}");
        let e = parse(&with_table(table, &line)).map(drop).expect_err(name);
        assert!(!e.to_string().contains(PLANTED), "{e}");
    }
    for (table, line) in [
        (
            "env",
            r#"{ MAX_TOKENS = "1024", API_KEYS = "3", N_SECRETS = "2" }"#,
        ),
        ("preset_globals", r#"{ n-tokens = "5", passwords = "0" }"#),
    ] {
        parse(&with_table(table, line)).unwrap_or_else(|e| panic!("{line}: {e}"));
    }
}

/// Verifies: REQ-SEC-006/AC1, REQ-CFG-003/AC2, REQ-CFG-004/AC2
///
/// An unknown key can be a mistyped place of secrets: its value is not said, its near name is.
#[test]
fn an_unknown_key_says_no_value() {
    let helper =
        "[helpers.h]\nrole = \"embedding\"\nruntime = \"rt\"\nmodel = \"/h\"\nport = 9001\n";
    for (text, near) in [
        (
            profile_line(r#"proces_env = "HF_TOKEN=ZZPLANTED""#),
            Some("process_env"),
        ),
        (
            profile_line(r#"extra_arg = "ZZPLANTED""#),
            Some("extra_args"),
        ),
        (
            profile_line(r#"extra_arg = ["ZZPLANTED"]"#),
            Some("extra_args"),
        ),
        (profile_line(r#"ctx_siz = "ZZPLANTED""#), Some("ctx_size")),
        (profile_line(r#"hf = "ZZPLANTED""#), None),
        (runtime_line(r#"evn = "HF_TOKEN=ZZPLANTED""#), Some("env")),
        (
            format!("{BASE}\n{helper}proces_env = \"ZZPLANTED\"\n"),
            Some("process_env"),
        ),
        (daemon_line(r#"prot = "ZZPLANTED""#), Some("port")),
        (format!("proces_env = \"ZZPLANTED\"\n{BASE}"), None),
    ] {
        let e = parse(&text).map(drop).expect_err(&text);
        let said = format!("{e} {e:?}");
        assert!(!said.contains("PLANTED"), "{said}");
        assert!(e.line.is_some() && e.col.is_some(), "{e}");
        if let Some(near) = near {
            let hint = e.hint.clone().unwrap_or_default();
            assert!(hint.contains(&format!("`{near}`")), "{near}: {e}");
        }
    }
    let e = parse(&profile_line(r#"proces_env = "ZZPLANTED""#))
        .map(drop)
        .unwrap_err();
    assert_eq!(e.found, "string (value not shown)", "{e}");

    // v1, and a file of profiles/
    let v1 = "[profiles.a]\nmodel = \"m\"\nproces_env = \"ZZPLANTED\"\n";
    let e = lazyllama::config::parse(v1, Path::new("/cfg/config.toml"), &|_| None)
        .map(drop)
        .unwrap_err();
    assert!(!format!("{e} {e:?}").contains("PLANTED"), "{e}");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("profiles/F.toml"),
        "runtime = \"rt\"\nmodel = \"/m\"\nproces_env = \"ZZPLANTED\"\n",
    )
    .unwrap();
    let path = write(dir.path(), "config.toml", BASE);
    let e = lazyllama::config::load(Some(&path), &|_| None)
        .map(drop)
        .unwrap_err();
    assert!(!format!("{e} {e:?}").contains("PLANTED"), "{e}");
    assert!(e.key.ends_with("proces_env"), "{e}");
}

/// Verifies: REQ-SEC-003/AC3
///
/// Files, counts, switches and lists of header names are no secret. The options are
/// those of the two captured helps whose name only looks like one.
#[test]
fn a_name_that_only_looks_like_a_secret_stays_valid() {
    for (table, line) in [
        ("extra_args", r#"["--api-key-file", "/k/key"]"#),
        ("extra_args", r#"["--ssl-key-file=/k/tls.pem"]"#),
        (
            "extra_args",
            r#"["--image-max-tokens", "1024", "--image-min-tokens", "8"]"#,
        ),
        (
            "extra_args",
            r#"["--checkpoint-every-n-tokens", "-1", "--mtmd-batch-max-tokens=2"]"#,
        ),
        ("extra_args", r#"["--tts-use-guide-tokens", "--verbose"]"#),
        (
            "extra_args",
            r#"["--cors-headers", "Authorization,Content-Type"]"#,
        ),
        ("extra_args", r#"["--api-key", ""]"#),
        (
            "env",
            r#"{ HF_TOKEN_PATH = "/k/t", LLAMA_ARG_API_KEY_FILE = "/k/a" }"#,
        ),
        (
            "env",
            r#"{ LLAMA_ARG_SSL_KEY_FILE = "/k/s", LLAMA_ARG_IMAGE_MAX_TOKENS = "9" }"#,
        ),
        (
            "env",
            r#"{ TOKENIZERS_PARALLELISM = "false", https_proxy = "http://h:1" }"#,
        ),
        (
            "env",
            r#"{ TIKTOKEN_CACHE_DIR = "/x", SSLKEYLOGFILE = "/x", TOKEN_STORE_DIR = "/y" }"#,
        ),
        (
            "preset_globals",
            r#"{ image-max-tokens = "1024", api-key-file = "/k", api-key = "" }"#,
        ),
        ("preset_globals", r#"{ checkpoint-every-n-tokens = "-1" }"#),
        ("env", r#"{ MAX_TOKENS = "64", HF_TOKEN = "" }"#),
    ] {
        parse(&with_table(table, line)).unwrap_or_else(|e| panic!("{line}: {e}"));
    }
}

/// Verifies: REQ-CFG-003/AC2
///
/// The example of the criterion, word for word.
#[test]
fn the_example_of_a_wrong_type_is_reported_as_specified() {
    let head =
        "schema_version = 2\n\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"llama-server\"\n";
    let head = format!("{head}{}", "# .\n".repeat(39 - head.lines().count()));
    let text = format!(
        "{head}[profiles.qwen36]\nruntime = \"r\"\nctx_size = \"32768k\"\nmodel = \"/m\"\n"
    );
    assert_eq!(text.lines().nth(41), Some("ctx_size = \"32768k\""));
    let said = parse(&text).map(drop).unwrap_err().to_string();
    for part in [
        "config.toml:42",
        "profiles.qwen36.ctx_size",
        "expected integer",
        "found string \"32768k\"",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

fn profile_line(line: &str) -> String {
    format!("{BASE}{line}\n")
}

fn runtime_line(line: &str) -> String {
    BASE.replace("llama-server\"\n", &format!("llama-server\"\n{line}\n"))
}

fn daemon_line(line: &str) -> String {
    format!("{BASE}\n[daemon]\n{line}\n")
}

/// Verifies: REQ-CFG-003/AC2, REQ-CFG-006/AC1
///
/// The diagnostic names the value found, also a number, an enumeration and a reference.
#[test]
fn a_diagnostic_names_the_value_found() {
    for (text, found) in [
        (profile_line(r#"ctx_size = "big""#), r#"string "big""#),
        (profile_line("ctx_size = -5"), "-5"),
        (profile_line(r#"serve = "sometimes""#), "sometimes"),
        (runtime_line(r#"channel = "nightly""#), "nightly"),
        (daemon_line(r#"port = "eighty""#), r#"string "eighty""#),
        (daemon_line("port = 99999"), "99999"),
        (daemon_line("port = 0"), "0"),
        (daemon_line(r#"default_runtime = "gone""#), r#""gone""#),
        (
            daemon_line(r#"preload_profile = "gone too""#),
            r#""gone too""#,
        ),
        (daemon_line(r#"runtime_process_mode = "auto""#), "auto"),
    ] {
        let e = parse(&text).map(drop).expect_err(&text);
        assert!(e.found.contains(found), "{found}: {e}");
        assert!(e.line.is_some() && e.col.is_some(), "{e}");
    }
}

/// Verifies: REQ-CFG-006/AC1, REQ-CFG-003/AC2, REQ-SEC-006/AC1
///
/// Where the value can be a secret, by its place or by its form, only its type is said.
#[test]
fn a_diagnostic_hides_a_value_that_can_be_a_secret() {
    let by_place = [
        profile_line(r#"extra_args = "ZZPLANTED""#),
        profile_line(r#"process_env = "ZZPLANTED""#),
        runtime_line(r#"env = "ZZPLANTED""#),
        runtime_line(r#"preset_globals = "ZZPLANTED""#),
        profile_line(r#"hf_token = "ZZPLANTED""#),
        daemon_line(r#"api_key = "ZZPLANTED""#),
        format!("{BASE}\n[security]\nrequire_auth = \"ZZPLANTED\"\n"),
        format!("{BASE}\n[security]\ncontrol_token_env = 987654321\n"),
    ];
    let by_form = [
        profile_line(r#"ctx_size = "--hf-token ZZPLANTED""#),
        profile_line(r#"ctx_size = "x --api-key=ZZPLANTED""#),
        profile_line(r#"ctx_size = "http://u:ZZPLANTED@h""#),
        profile_line(r#"serve = "Bearer ZZPLANTED""#),
        daemon_line(r#"port = "https://h/?token=ZZPLANTED""#),
        daemon_line(r#"default_runtime = "u:ZZPLANTED@h""#),
    ];
    // syntax errors show no source line
    let syntax = [
        profile_line(r#"description = "ZZPLANTED"#),
        profile_line("description = ZZPLANTED"),
        profile_line("ZZ PLANTED = 1"),
    ];
    for text in by_place.iter().chain(&by_form).chain(&syntax) {
        let e = parse(text).map(drop).expect_err(text);
        let said = format!("{e} {e:?}");
        assert!(
            !said.contains("PLANTED") && !said.contains("987654321"),
            "{text}: {said}"
        );
    }
}

/// Verifies: REQ-SEC-003/AC3
///
/// The forms that the third attack round found accepted.
#[test]
fn a_secret_in_a_less_usual_form_is_invalid() {
    for (table, line) in [
        ("env", r##"{ https_proxy = "user:#@host:1" }"##),
        ("env", r##"{ HTTP_PROXY = "u:pa/ss#@host:1" }"##),
        ("env", r##"{ http_proxy = "http://u:pa/#@host:1" }"##),
        ("env", r##"{ AUTHORIZATION = "#" }"##),
        ("preset_globals", r##"{ " hft" = "#" }"##),
        ("preset_globals", r##"{ "hft " = "#" }"##),
        ("extra_args", r##"["--model-url", "https://#@h/m.gguf"]"##),
        (
            "extra_args",
            r##"["--model-url", "https://h/m.gguf?token=#"]"##,
        ),
        (
            "extra_args",
            r##"["-mu", "https://h/m.gguf?x=1&api_key=#"]"##,
        ),
        ("env", r##"{ LLAMA_ARG_MODEL_URL = "https://#@h/m" }"##),
    ] {
        let text = with_table(table, &line.replace('#', PLANTED));
        let e = parse(&text).map(drop).expect_err(line);
        assert!(!format!("{e} {e:?}").contains(PLANTED), "{line}: {e}");
    }
    for line in [
        r#"["--model-url", "https://h/m.gguf?download=true"]"#,
        r#"["--model-url", "https://h:8080/a@b/m.gguf"]"#,
    ] {
        parse(&with_table("extra_args", line)).unwrap();
    }
}

/// Verifies: REQ-CFG-013/AC1, REQ-SEC-006/AC1
///
/// A flag that nothing confirms can be a mistyped credential flag: `config check` hides what
/// follows it, and says so.
#[test]
fn config_check_hides_the_value_after_a_flag_it_cannot_confirm() {
    let dir = tempfile::tempdir().unwrap();
    for extra in [
        r#"["--hf-tokn", "ZZPLANTED"]"#,
        r#"["--api-ky=ZZPLANTED"]"#,
        r#"["--ui-mcp-proxy-hedaer", "ZZPLANTED"]"#,
        // what is hidden in the flag itself stays hidden
        r#"["--api-ky:ZZPLANTED", "x"]"#,
        r#"["--hf-tokn\"ZZPLANTED\"", "x"]"#,
        r#"["--x ZZPLANTED=1"]"#,
    ] {
        let path = write(dir.path(), "config.toml", &with_table("extra_args", extra));
        let out = assert_cmd::Command::cargo_bin("lazyllama")
            .unwrap()
            .args(["--config", path.to_str().unwrap(), "config", "check"])
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!said.contains("PLANTED"), "{extra}: {said}");
        assert!(said.contains("cannot confirm"), "{extra}: {said}");
    }
}
