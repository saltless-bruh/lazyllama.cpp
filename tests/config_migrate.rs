#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)] // tests may unwrap: a panic is the failure signal
//! T4.6: config migration v1 → v2 (REQ-CFG-010, REQ-CFG-012/AC1, REQ-MIG-007/AC7).
mod common;

use lazyllama::config::migrate::{self, RouterIni};
use lazyllama::config::{self, ConfigError, ConfigV1, ConfigV2, Env, SchemaVersion, parse_v2};
use lazyllama::runtime::preset::{self, PresetEntry, PresetFormat};
use lazyllama::runtime::resolved::{ResolvedArgs, resolve_args};
use proptest::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const KNOWN_GOOD: &str = include_str!("fixtures/router/known-good.ini");
const SECRET: &str = "s3cr3t-value-0123456789";

fn env(k: &str) -> Option<String> {
    (k == "HOME").then(|| "/h".to_string())
}
const ENV: Env = &env;

type Ini = BTreeMap<String, BTreeMap<String, String>>;

/// The known-good INI with its placeholders filled in.
fn known_good() -> String {
    KNOWN_GOOD
        .replace("${MODELS_DIR}", "/m")
        .replace("${HOME}", "/h")
}

/// A v1 config whose `router_ini` is `ini`.
fn v1_text(ini: &Path) -> String {
    format!(
        "control_port = 8765\nport = 8080\nllama_server = \"/opt/rt/llama-server\"\n\
         router_ini = \"{}\"\nruntime_process_mode = \"managed\"\n\n\
         [profiles.A_STD]\nmodel = \"/m/llama.cpp/models/Qwen3.5-9B-MTP-UD-Q5_K_XL.gguf\"\n\
         est_vram_gb = 7.5\nest_ram_gb = 2.0\n",
        ini.display()
    )
}

struct Site {
    dir: tempfile::TempDir,
    config: PathBuf,
    ini: PathBuf,
}

impl Site {
    fn new(config_text: impl Fn(&Path) -> String, ini_text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("router.ini");
        std::fs::write(&ini, ini_text).unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, config_text(&ini)).unwrap();
        Site { dir, config, ini }
    }
    fn known_good() -> Self {
        Self::new(v1_text, &known_good())
    }
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }
    /// Every file in the dir with its bytes: proves nothing was written or changed.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        self.names()
            .into_iter()
            .map(|n| {
                let b = std::fs::read(self.dir.path().join(&n)).unwrap();
                (n, b)
            })
            .collect()
    }
    fn migrate(&self) -> Result<migrate::MigrateReport, ConfigError> {
        migrate::write(&self.config, None, ENV)
    }
    fn migrated(&self) -> ConfigV2 {
        self.migrate().unwrap();
        let text = std::fs::read_to_string(&self.config).unwrap();
        parse_v2(&text, &self.config, ENV).unwrap()
    }
}

fn v1(text: &str) -> ConfigV1 {
    config::parse(text, Path::new("/cfg/config.toml"), ENV).unwrap()
}

fn to_v2(text: &str, ini: Option<&str>) -> Result<(ConfigV2, Vec<String>), ConfigError> {
    let ini_path = Path::new("/cfg/router.ini");
    migrate::to_v2(
        &v1(text),
        Path::new("/cfg/config.toml"),
        ini.map(|t| RouterIni {
            text: t,
            path: ini_path,
        }),
    )
}

/// Parse an INI the way the router reads it: `[section]`, `key = value`, whole-line `;` and `#`
/// comments, ` ;` starts a trailing comment.
fn parse_ini(text: &str) -> Ini {
    let mut out: Ini = BTreeMap::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            out.entry(section.clone()).or_default();
        } else if let Some((k, v)) = line.split_once('=') {
            let v = v.split_once(" ;").map_or(v, |(head, _)| head);
            out.entry(section.clone())
                .or_default()
                .insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}

/// The preset the daemon generates for the migrated config: the same `render` call with the
/// same format, the runtime's `[*]` globals and the profiles of that runtime.
fn generated_preset(cfg: &ConfigV2, runtime: &str) -> String {
    let resolved: Vec<(String, PathBuf, ResolvedArgs)> = cfg
        .profiles
        .iter()
        .filter(|(_, p)| p.runtime == runtime)
        .map(|(id, p)| (id.clone(), p.model.clone(), resolve_args(p).unwrap()))
        .collect();
    let entries: Vec<PresetEntry<'_>> = resolved
        .iter()
        .map(|(id, model, args)| PresetEntry { id, model, args })
        .collect();
    let globals: Vec<(String, String)> = cfg
        .runtimes
        .get(runtime)
        .map(|r| r.preset_globals.clone().into_iter().collect())
        .unwrap_or_default();
    preset::render(PresetFormat::UPSTREAM_ROUTER, &entries, &globals).unwrap()
}

/// The comparison rule of REQ-CFG-010/AC2: same sections, same keys, same values. The only
/// normalization: a registry param written with a short spelling in a model section is
/// rendered with the registry's own long spelling (`ngl` → `n-gpu-layers`); `[*]` keys and
/// every value are compared as written.
fn canonical(ini: &Ini) -> Ini {
    fn long(k: &str) -> &str {
        match k {
            "ngl" => "n-gpu-layers",
            "c" => "ctx-size",
            "ot" => "override-tensor",
            other => other,
        }
    }
    ini.iter()
        .map(|(s, kv)| {
            let kv = kv
                .iter()
                .map(|(k, v)| {
                    let k = if s == "*" { k.as_str() } else { long(k) };
                    (k.to_string(), v.clone())
                })
                .collect();
            (s.clone(), kv)
        })
        .collect()
}

// ------------------------------------------------------------------ AC1: valid v2

/// Verifies: REQ-CFG-010/AC1
#[test]
fn known_good_ini_migrates_to_valid_v2() {
    let site = Site::known_good();
    let report = site.migrate().unwrap();
    assert!(report.backup.exists());
    let text = std::fs::read_to_string(&site.config).unwrap();
    // The file is v2, and the loader accepts it as v2 (same validation as any v2 file).
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    assert_eq!(loaded.version, SchemaVersion::V2, "{text}");
    let cfg = loaded.config;
    assert_eq!(
        cfg.profiles.keys().map(String::as_str).collect::<Vec<_>>(),
        ["A_FOCUS", "A_STD", "B"],
        "every router section is a profile, case kept"
    );
    let a = &cfg.profiles["A_STD"];
    assert_eq!(a.runtime, "default");
    assert_eq!(
        a.model,
        Path::new("/m/llama.cpp/models/Qwen3.5-9B-MTP-UD-Q5_K_XL.gguf")
    );
    assert_eq!(a.params["ctx_size"], toml::Value::Integer(65536));
    assert_eq!(
        a.est_vram_gb,
        Some(7.5),
        "the v1 [profiles.A_STD] entry is merged"
    );
    assert_eq!(a.est_ram_gb, Some(2.0));
    let f = &cfg.profiles["A_FOCUS"];
    assert_eq!(f.params["ubatch"], toml::Value::Integer(512));
    assert_eq!(
        f.extra_args,
        ["--stop-timeout", "300"],
        "a key outside the registry"
    );
    let b = &cfg.profiles["B"];
    assert_eq!(
        b.params["override_tensor"],
        toml::Value::Array(vec![toml::Value::String(".ffn_.*_exps.=CPU".into())])
    );
    let rt = &cfg.runtimes["default"];
    assert_eq!(rt.server, Path::new("/opt/rt/llama-server"));
    assert_eq!(
        rt.preset_globals["flash-attn"], "on",
        "[*] becomes runtime globals"
    );
    assert_eq!(rt.preset_globals["ngl"], "99");
    assert_eq!(cfg.daemon.port, 8765);
    assert_eq!(cfg.upstream.port, 8080);
    assert!(
        !text.contains("router_ini") && !text.contains("legacy"),
        "the v1 router_ini key does not survive: {text}"
    );
    assert!(
        report.notes.iter().any(|n| n.contains("router_ini")),
        "the operator is told the INI is no longer used: {:?}",
        report.notes
    );
}

// ------------------------------------------------------------------ AC2: round trip

/// Verifies: REQ-CFG-010/AC2
#[test]
fn preset_of_migrated_known_good_equals_the_original_ini() {
    let site = Site::known_good();
    let cfg = site.migrated();
    let original = parse_ini(&known_good());
    let generated = generated_preset(&cfg, "default");
    assert_eq!(
        canonical(&parse_ini(&generated)),
        canonical(&original),
        "generated:\n{generated}"
    );
    // No normalization was needed for this fixture.
    assert_eq!(parse_ini(&generated), original);
}

fn section_id() -> impl Strategy<Value = String> {
    "[A-Za-z][A-Za-z0-9_.-]{0,9}"
}

/// One generated model-section key: `(key, value)` pools by how the registry treats the key.
fn section_key() -> impl Strategy<Value = (String, String)> {
    prop_oneof![
        (0u32..2_000_000).prop_map(|n| ("ctx-size".to_string(), n.to_string())),
        (0u32..8192).prop_map(|n| ("ubatch-size".to_string(), n.to_string())),
        (0u32..8192).prop_map(|n| ("batch-size".to_string(), n.to_string())),
        (-1i32..200).prop_map(|n| ("n-gpu-layers".to_string(), n.to_string())),
        (-1i32..64).prop_map(|n| ("threads".to_string(), n.to_string())),
        prop::sample::select(vec!["on", "off", "auto"])
            .prop_map(|v| ("flash-attn".to_string(), v.to_string())),
        prop::sample::select(vec!["q8_0", "f16", "q4_0"])
            .prop_map(|v| ("cache-type-k".to_string(), v.to_string())),
        prop::sample::select(vec!["a=CPU", ".ffn_.*_exps.=CPU", "a=CPU,b=CUDA0"])
            .prop_map(|v| ("override-tensor".to_string(), v.to_string())),
        Just(("mlock".to_string(), "true".to_string())),
        prop::sample::select(vec!["0.25", "2.5", "10000.5"])
            .prop_map(|v| ("rope-freq-base".to_string(), v.to_string())),
        // Short spellings of registry params (never also set in `[*]`, see `global_key`).
        (-1i32..200).prop_map(|n| ("ngl".to_string(), n.to_string())),
        (0u32..9000).prop_map(|n| ("c".to_string(), n.to_string())),
        Just(("ot".to_string(), "x=CPU".to_string())),
        // Keys the registry does not know.
        (0u32..900).prop_map(|n| ("stop-timeout".to_string(), n.to_string())),
        Just(("load-on-startup".to_string(), "true".to_string())),
        Just((
            "custom-flag".to_string(),
            "some value, with spaces".to_string()
        )),
        Just(("custom-neg".to_string(), "-5".to_string())),
        Just(("custom-flagish".to_string(), "-abc".to_string())),
        Just(("custom-eq".to_string(), "a=b".to_string())),
    ]
}

fn global_key() -> impl Strategy<Value = (String, String)> {
    prop::sample::select(vec![
        ("flash-attn", "on"),
        ("threads", "7"),
        ("batch-size", "2048"),
        ("stop-timeout", "60"),
        ("x-global", "1"),
    ])
    .prop_map(|(k, v)| (k.to_string(), v.to_string()))
}

/// Two section names that differ only by case would be rejected, so keep the first.
fn unique_ids(ids: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    ids.into_iter()
        .filter(|i| seen.insert(i.to_ascii_lowercase()))
        .collect()
}

fn ini_text(globals: &[(String, String)], sections: &[(String, Vec<(String, String)>)]) -> String {
    let mut out = String::from("; generated router.ini\n");
    if !globals.is_empty() {
        out.push_str("[*]\n");
        for (k, v) in globals {
            out.push_str(&format!("{k} = {v}   ; trailing comment\n"));
        }
        out.push('\n');
    }
    for (id, keys) in sections {
        out.push_str(&format!("[{id}]\n# a comment\nmodel = /m/{id}.gguf\n"));
        for (k, v) in keys {
            out.push_str(&format!("{k}={v}\n"));
        }
        out.push('\n');
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Verifies: REQ-CFG-010/AC2
    #[test]
    fn preset_of_migrated_equals_original_ini(
        ids in prop::collection::vec(section_id(), 1..5),
        key_sets in prop::collection::vec(prop::collection::btree_map(
            section_key().prop_map(|(k, _)| k), Just(()), 0..8), 5),
        vals in prop::collection::vec(section_key(), 40),
        globals in prop::collection::btree_map(global_key().prop_map(|(k, _)| k), Just(()), 0..4),
    ) {
        // Pick values by key from the generated pool so each key has a valid value.
        let by_key: BTreeMap<String, String> = vals.into_iter().collect();
        let globals: Vec<(String, String)> = globals
            .keys()
            .map(|k| {
                let v = match k.as_str() { "flash-attn" => "on", "threads" => "7",
                    "batch-size" => "2048", "stop-timeout" => "60", _ => "1" };
                (k.clone(), v.to_string())
            })
            .collect();
        let ids = unique_ids(ids);
        let sections: Vec<(String, Vec<(String, String)>)> = ids
            .iter()
            .zip(key_sets)
            .map(|(id, mut keys)| {
                // One setting under two spellings is refused (see the short-spelling test).
                for (short, long) in [("ngl", "n-gpu-layers"), ("c", "ctx-size"), ("ot", "override-tensor")] {
                    if keys.contains_key(long) {
                        keys.remove(short);
                    }
                }
                let kv = keys
                    .keys()
                    .map(|k| (k.clone(), by_key.get(k).cloned().unwrap_or_else(|| default_value(k))))
                    .collect();
                (id.clone(), kv)
            })
            .collect();
        let text = ini_text(&globals, &sections);
        let (cfg, _notes) = to_v2(
            "control_port = 8765\nport = 8080\nllama_server = \"/opt/rt/llama-server\"\n",
            Some(&text),
        ).unwrap_or_else(|e| panic!("{e}\n--- ini ---\n{text}"));
        let generated = generated_preset(&cfg, "default");
        prop_assert_eq!(
            canonical(&parse_ini(&generated)),
            canonical(&parse_ini(&text)),
            "ini:\n{}\ngenerated:\n{}", text, generated
        );
        // The result is a valid v2 file once written.
        let doc = toml::to_string(&cfg).unwrap();
        parse_v2(&doc, Path::new("/cfg/config.toml"), ENV)
            .unwrap_or_else(|e| panic!("{e}\n{doc}"));
    }
}

/// A valid value for a section key the value pool did not produce.
fn default_value(key: &str) -> String {
    match key {
        "ctx-size" | "ubatch-size" | "batch-size" | "c" | "stop-timeout" => "512".into(),
        "n-gpu-layers" | "ngl" | "threads" => "8".into(),
        "flash-attn" => "on".into(),
        "cache-type-k" => "q8_0".into(),
        "override-tensor" | "ot" => "a=CPU".into(),
        "mlock" | "load-on-startup" => "true".into(),
        "rope-freq-base" => "2.5".into(),
        "custom-neg" => "-5".into(),
        "custom-flagish" => "-abc".into(),
        "custom-eq" => "a=b".into(),
        _ => "some value, with spaces".into(),
    }
}

// ------------------------------------------------------------------ AC3: backup, atomic

/// Verifies: REQ-CFG-010/AC3, REQ-CFG-012/AC1
#[test]
fn migrate_backs_up_and_writes_atomically() {
    use std::os::unix::fs::PermissionsExt;
    let site = Site::known_good();
    let before = std::fs::read(&site.config).unwrap();
    let ini_before = std::fs::read(&site.ini).unwrap();
    std::fs::set_permissions(&site.config, std::fs::Permissions::from_mode(0o640)).unwrap();
    // An older backup is never overwritten: the new one gets the next free name.
    let old = site.dir.path().join("config.toml.v1.bak");
    std::fs::write(&old, "older backup").unwrap();

    let report = site.migrate().unwrap();

    assert_ne!(report.backup, old);
    assert_eq!(
        std::fs::read(&report.backup).unwrap(),
        before,
        "backup holds the v1 bytes"
    );
    assert_eq!(std::fs::read(&old).unwrap(), b"older backup");
    let ini_backup = report
        .router_ini_backup
        .expect("the router INI is backed up too");
    assert_eq!(std::fs::read(&ini_backup).unwrap(), ini_before);
    assert_eq!(
        ini_backup.parent(),
        site.config.parent(),
        "the copy sits beside the config, not in the INI's directory"
    );
    assert_eq!(
        std::fs::read(&site.ini).unwrap(),
        ini_before,
        "the router INI is read only"
    );
    assert_ne!(
        std::fs::read(&site.config).unwrap(),
        before,
        "the config is rewritten"
    );
    let mode = std::fs::metadata(&site.config)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640, "the file mode is kept");
    let backup_mode = std::fs::metadata(&report.backup)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(backup_mode, 0o640, "the backup keeps the mode too");
    assert!(
        site.names().iter().all(|n| !n.contains(".tmp")),
        "no temp file is left: {:?}",
        site.names()
    );
}

/// Verifies: REQ-CFG-010/AC3, REQ-CFG-012/AC1
#[test]
fn a_refused_migration_writes_nothing() {
    // Already v2: nothing to migrate.
    let site = Site::known_good();
    site.migrate().unwrap();
    let snap = site.snapshot();
    let e = site.migrate().unwrap_err();
    assert!(e.to_string().contains("schema_version"), "{e}");
    assert_eq!(site.snapshot(), snap, "no second backup, no rewrite");

    // A refusal before the write leaves no backup and no temp file either.
    let site = Site::new(
        |ini| {
            format!(
                "{}infer_bearer = \"{SECRET}\"\n",
                v1_text(ini)
                    .replace("[profiles", "#[profiles")
                    .split("#[profiles")
                    .next()
                    .unwrap()
            )
        },
        &known_good(),
    );
    let snap = site.snapshot();
    assert!(site.migrate().is_err());
    assert_eq!(site.snapshot(), snap);
}

// ------------------------------------------------------------------ MIG-007/AC7

/// Verifies: REQ-MIG-007/AC7, REQ-CFG-010/AC3
#[test]
fn loading_v1_writes_nothing() {
    let site = Site::known_good();
    let snap = site.snapshot();
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    assert_eq!(loaded.version, SchemaVersion::V1);
    assert_eq!(site.snapshot(), snap, "no file written, changed or added");
    assert!(
        loaded.notes.iter().any(|n| n.contains("deprecated")),
        "{:?}",
        loaded.notes
    );
    // The daemon runs on the same mapping `config migrate` writes.
    let cfg = loaded.config;
    assert_eq!(
        cfg.profiles.keys().map(String::as_str).collect::<Vec<_>>(),
        ["A_FOCUS", "A_STD", "B"]
    );
    assert_eq!(cfg.profiles["A_STD"].est_vram_gb, Some(7.5));
    assert!(
        cfg.legacy.router_ini.is_some(),
        "the operator's INI is still passed to the router"
    );
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn v1_without_router_ini_converts_and_starts() {
    // No router_ini at all (external mode): the v1 profiles are the profiles, no router ones.
    let text = "control_port = 8765\nport = 8080\n\n[profiles.A]\nmodel = \"/m/a.gguf\"\n";
    let (cfg, _) = to_v2(text, None).unwrap();
    assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["A"]);
    let site = Site::new(|_| text.to_string(), "");
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    assert_eq!(loaded.config.profiles.len(), 1);

    // A router_ini that is empty, or that does not exist: zero router profiles, still loads.
    let with_ini = "control_port = 8765\nport = 8080\nrouter_ini = \"/nope/router.ini\"\n";
    let site = Site::new(|_| with_ini.to_string(), "");
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    assert!(loaded.config.profiles.is_empty());
    assert!(
        loaded
            .notes
            .iter()
            .any(|n| n.contains("router_ini") && n.contains("/nope/router.ini")),
        "{:?}",
        loaded.notes
    );
    let empty = Site::new(v1_text_without_profiles, "; nothing here\n");
    let loaded = config::load(Some(&empty.config), ENV).unwrap();
    assert!(loaded.config.profiles.is_empty());
    // `config migrate` is stricter than a load: it never drops what it cannot read.
    assert!(migrate::write(&site.config, None, ENV).is_err());
}

fn v1_text_without_profiles(ini: &Path) -> String {
    format!(
        "control_port = 8765\nport = 8080\nrouter_ini = \"{}\"\n",
        ini.display()
    )
}

/// Verifies: REQ-MIG-007/AC7
#[tokio::test]
async fn a_daemon_on_a_v1_config_without_router_ini_lists_the_profiles_with_a_model_file() {
    let models = tempfile::tempdir().unwrap();
    let gguf = models.path().join("a.gguf");
    std::fs::write(&gguf, b"GGUF").unwrap();
    let d = common::DaemonProc::start_setsid(&format!(
        "[profiles.A]\nmodel = \"{}\"\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n",
        gguf.display()
    ));
    assert_eq!(
        d.wait_healthz(std::time::Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let body: serde_json::Value = reqwest::get(d.url("/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("{body}"))
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, ["A"], "{body}");
}

// ------------------------------------------------------------------ Review Focus 2

/// Verifies: REQ-CFG-009/AC2, REQ-CFG-010/AC1
#[test]
fn case_only_duplicate_sections_are_rejected() {
    let ini = "[B]\nmodel = /m/b.gguf\n\n[b]\nmodel = /m/b2.gguf\n";
    let e = to_v2("control_port = 8765\n", Some(ini))
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("`B`") && e.contains("`b`"),
        "both names appear: {e}"
    );
    assert!(
        e.contains("CONFIG_INVALID") || e.contains("ignoring ASCII case"),
        "{e}"
    );

    // At load: the daemon would not start on it.
    let site = Site::new(|ini| format!("{}\n", v1_text_without_profiles(ini)), ini);
    let e = config::load(Some(&site.config), ENV)
        .unwrap_err()
        .to_string();
    assert!(e.contains("`B`") && e.contains("`b`"), "{e}");

    // At `config migrate`: nothing is written, not even a backup.
    let snap = site.snapshot();
    let e = site.migrate().unwrap_err().to_string();
    assert!(e.contains("`B`") && e.contains("`b`"), "{e}");
    assert_eq!(site.snapshot(), snap);

    // A v1 profile that differs from a router section only by case is the same clash.
    let e = to_v2(
        "[profiles.a_std]\nmodel = \"/m/x.gguf\"\n",
        Some("[A_STD]\nmodel = /m/x.gguf\n"),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("`a_std`") && e.contains("`A_STD`"), "{e}");
}

// ------------------------------------------------------------------ the mapping

const ALL_KEYS: &str = r#"
port = 9080
host = "127.0.0.1"
control_port = 9765
service_name = "my-router"
default_ngl = 20
default_ctx = 4096
router_base = "http://127.0.0.1:9080"
reserve_vram_gb = 1.5
reserve_ram_gb = 2.5
control_token_env = "LL_TOKEN"
client_key_env = "LL_CLIENT"
allow_query_token = true
max_body_bytes = 1048576
runtime_process_mode = "managed"
llama_server = "/opt/rt/llama-server"
preload_profile = "A"

[timeouts]
connect_ms = 1000
first_byte_ms = 2000
idle_ms = 3000

[process]
term_grace_ms = 4000

[profiles.A]
model = "/m/a.gguf"
offload = true
est_vram_gb = 3.0
est_ram_gb = 4.0
"#;

/// Verifies: REQ-CFG-010/AC1, REQ-MIG-007/AC7
#[test]
fn every_v1_key_maps_to_v2_or_is_noted() {
    let (cfg, notes) = to_v2(ALL_KEYS, None).unwrap();
    assert_eq!(cfg.upstream.port, 9080);
    assert_eq!(cfg.daemon.port, 9765);
    assert_eq!(
        cfg.runtimes["default"].server,
        Path::new("/opt/rt/llama-server")
    );
    assert_eq!(cfg.daemon.default_runtime.as_deref(), Some("default"));
    assert_eq!(
        cfg.daemon.runtime_process_mode,
        Some(config::ProcessMode::Managed)
    );
    assert_eq!(cfg.daemon.service_name.as_deref(), Some("my-router"));
    assert_eq!(cfg.daemon.preload_profile.as_deref(), Some("A"));
    assert_eq!(cfg.daemon.timeouts.first_byte_ms, 2000);
    assert_eq!(cfg.daemon.process.term_grace_ms, 4000);
    assert_eq!(cfg.daemon.max_body_bytes, 1_048_576);
    assert!(cfg.daemon.allow_query_token);
    assert_eq!(cfg.security.control_token_env.as_deref(), Some("LL_TOKEN"));
    assert_eq!(cfg.security.client_key_env.as_deref(), Some("LL_CLIENT"));
    assert!(!cfg.security.require_auth, "a v1 file never required auth");
    assert_eq!(cfg.oracle.reserve_vram_gb, Some(1.5));
    assert_eq!(cfg.oracle.reserve_ram_gb, Some(2.5));
    for key in ["default_ngl", "default_ctx", "router_base", "offload"] {
        assert!(
            notes.iter().any(|n| n.contains(key)),
            "{key} has no v2 key, so a note says it was dropped: {notes:?}"
        );
    }
    // In memory the daemon still reads the v1-only values.
    assert_eq!(cfg.legacy.default_ngl, Some(20));
    assert_eq!(cfg.legacy.default_ctx, Some(4096));
    assert!(cfg.legacy.offload_profiles.contains("A"));
    // The written form validates and carries none of them.
    let mut written = cfg.clone();
    written.legacy = Default::default();
    let doc = toml::to_string(&written).unwrap();
    parse_v2(&doc, Path::new("/cfg/config.toml"), ENV).unwrap_or_else(|e| panic!("{e}\n{doc}"));
}

/// Verifies: REQ-CFG-010/AC1, REQ-SEC-006/AC1
#[test]
fn a_non_loopback_host_is_an_error_naming_the_key() {
    for host in ["0.0.0.0", "192.168.1.5", "example.com", "::"] {
        let e = to_v2(&format!("host = \"{host}\"\n"), None).unwrap_err();
        assert_eq!(e.key, "host", "{host}: {e}");
        assert!(e.to_string().contains(host), "{e}");
    }
    for host in ["127.0.0.1", "localhost", "::1", "127.0.0.2"] {
        to_v2(&format!("host = \"{host}\"\n"), None).unwrap_or_else(|e| panic!("{host}: {e}"));
    }
}

/// Verifies: REQ-SEC-003/AC4, REQ-CFG-010/AC1
#[test]
fn literal_secrets_load_with_a_warning_and_migrate_refuses_without_printing_them() {
    for (key, hint) in [
        ("infer_bearer", "upstream.api_key_env"),
        ("control_token", "control_token_env"),
    ] {
        let text = format!("{key} = \"{SECRET}\"\n");
        let (cfg, notes) = to_v2(&text, None).unwrap();
        assert!(
            notes
                .iter()
                .any(|n| n.contains(key) && n.contains("deprecated")),
            "{key}: {notes:?}"
        );
        assert!(notes.iter().all(|n| !n.contains(SECRET)), "{notes:?}");
        assert!(cfg.legacy.infer_bearer.is_some() || cfg.legacy.control_token.is_some());
        // The in-memory value keeps the secret for the daemon; the written form never has it.
        let mut written = cfg.clone();
        written.legacy = Default::default();
        assert!(!toml::to_string(&written).unwrap().contains(SECRET));

        let site = Site::new(|_| text.clone(), "");
        let snap = site.snapshot();
        let e = site.migrate().unwrap_err();
        assert!(e.to_string().contains(hint), "{e}");
        assert!(!format!("{e:?}").contains(SECRET) && !e.to_string().contains(SECRET));
        assert_eq!(site.snapshot(), snap, "nothing written");
    }
}

/// Verifies: REQ-CFG-010/AC1, REQ-CFG-004/AC1
#[test]
fn router_ini_problems_are_errors_that_name_the_line() {
    let cases: [(&str, &str, usize); 7] = [
        (
            "[A]\nmodel = /m/a.gguf\nctx-size = 1\nctx-size = 2\n",
            "ctx-size",
            4,
        ),
        ("[A]\nmodel = /m/a.gguf\njust-a-word\n", "key = value", 3),
        ("[A]\nmodel = /m/a.gguf\n[A]\nmodel = /m/a.gguf\n", "A", 3),
        ("[bad name]\nmodel = /m/a.gguf\n", "bad name", 1),
        ("[A]\nctx-size = 1\n", "model", 1),
        ("[A\nmodel = /m/a.gguf\n", "section header", 1),
        ("[A]\nmodel = /m/a.gguf\nctx-size = 12x\n", "ctx-size", 3),
    ];
    for (ini, needle, line) in cases {
        let e = to_v2("control_port = 8765\n", Some(ini)).expect_err(ini);
        assert!(e.to_string().contains(needle), "{needle}: {e}");
        assert_eq!(e.line, Some(line), "{ini:?}: {e}");
        assert_eq!(e.file, Path::new("/cfg/router.ini"), "{e}");
    }
    // A registry key the registry cannot express exactly is refused, never passed through.
    let e = to_v2(
        "control_port = 8765\n",
        Some("[A]\nmodel = /m/a.gguf\nno-jinja = true\n"),
    )
    .unwrap_err();
    assert!(e.to_string().contains("no-jinja"), "{e}");
}

/// Verifies: REQ-CFG-010/AC1
#[test]
fn a_short_spelling_that_overrides_a_global_is_refused() {
    let ini = "[*]\nngl = 99\n\n[A]\nmodel = /m/a.gguf\nngl = 20\n";
    let e = to_v2("control_port = 8765\n", Some(ini)).unwrap_err();
    assert!(
        e.to_string().contains("ngl") && e.to_string().contains("n-gpu-layers"),
        "{e}"
    );
    // One setting under two spellings in a section is refused too.
    let e = to_v2(
        "control_port = 8765\n",
        Some("[A]\nmodel = /m/a.gguf\nngl = 20\nn-gpu-layers = 21\n"),
    )
    .unwrap_err();
    assert!(e.to_string().contains("both set"), "{e}");
    assert_eq!(e.line, Some(4));
    // Without the clash a short spelling maps to the registry param.
    let (cfg, _) = to_v2(
        "control_port = 8765\nllama_server = \"/x/ls\"\n",
        Some("[A]\nmodel = /m/a.gguf\nngl = 20\n"),
    )
    .unwrap();
    assert_eq!(cfg.profiles["A"].params["ngl"], toml::Value::Integer(20));
}

/// Verifies: REQ-CFG-010/AC1
#[test]
fn router_sections_need_a_runtime_to_belong_to() {
    // No llama_server: a v1 external install. The in-memory conversion still works, but a
    // written v2 file could not validate, so `config migrate` says what to add.
    let text = "control_port = 8765\n";
    let ini = "[A]\nmodel = /m/a.gguf\n";
    to_v2(text, Some(ini)).unwrap();
    let site = Site::new(
        |ini| format!("{text}router_ini = \"{}\"\n", ini.display()),
        ini,
    );
    let snap = site.snapshot();
    let e = site.migrate().unwrap_err();
    assert!(e.to_string().contains("llama_server"), "{e}");
    assert_eq!(site.snapshot(), snap);
}

/// Verifies: REQ-CFG-010/AC1
///
/// The refusal names both ways out, so that an external-mode operator does not change to
/// managed mode, and a second `llama-server`, without knowing it.
#[test]
fn the_llama_server_refusal_names_external_and_managed_mode() {
    let site = Site::new(
        |ini| format!("control_port = 8765\nrouter_ini = \"{}\"\n", ini.display()),
        "[A]\nmodel = /m/a.gguf\n",
    );
    let said = site.migrate().unwrap_err().to_string();
    for part in [
        "`llama_server` with `runtime_process_mode = \"external\"` stays in external mode",
        "`llama_server` alone changes to managed mode",
        "starts its own llama-server",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

/// Verifies: REQ-CFG-010/AC1
#[test]
fn a_v1_profile_without_a_router_section_is_kept_and_a_model_clash_is_noted() {
    let text = "control_port = 8765\nllama_server = \"/x/ls\"\n\n\
                [profiles.OnlyV1]\nmodel = \"/m/v1.gguf\"\n\n\
                [profiles.A]\nmodel = \"/m/old.gguf\"\n";
    let (cfg, notes) = to_v2(text, Some("[A]\nmodel = /m/new.gguf\n")).unwrap();
    assert_eq!(cfg.profiles["OnlyV1"].model, Path::new("/m/v1.gguf"));
    assert_eq!(
        cfg.profiles["A"].model,
        Path::new("/m/new.gguf"),
        "the router's model runs"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("A") && n.contains("old.gguf")),
        "{notes:?}"
    );
}

// ------------------------------------------------------------------ the CLI

fn cli(site: &Site, args: &[&str]) -> std::process::Output {
    assert_cmd::Command::cargo_bin("lazyllama")
        .unwrap()
        .arg("--config")
        .arg(&site.config)
        .args(args)
        .env("HOME", site.dir.path())
        .env_remove("XDG_CONFIG_HOME")
        .timeout(std::time::Duration::from_secs(30))
        .output()
        .unwrap()
}

/// Verifies: REQ-CFG-010/AC1, REQ-CFG-010/AC3
#[test]
fn config_migrate_command_writes_the_file_and_reports() {
    let site = Site::known_good();
    let before = std::fs::read(&site.config).unwrap();
    let ini = site.ini.display().to_string();
    let out = cli(&site, &["config", "migrate", "--router-ini", &ini]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("config.toml.v1.bak"),
        "the backup is named: {stdout}"
    );
    assert_eq!(
        config::load(Some(&site.config), ENV).unwrap().version,
        SchemaVersion::V2
    );
    assert!(
        site.names()
            .iter()
            .any(|n| std::fs::read(site.dir.path().join(n)).unwrap() == before)
    );

    // Again: already v2, exit 2 and nothing changes.
    let snap = site.snapshot();
    let out = cli(&site, &["config", "migrate"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(site.snapshot(), snap);
}

/// Verifies: REQ-CFG-010/AC1, REQ-SEC-003/AC4
#[test]
fn config_migrate_command_never_prints_a_secret() {
    let site = Site::new(|_| format!("infer_bearer = \"{SECRET}\"\n"), "");
    let out = cli(&site, &["config", "migrate"]);
    assert_eq!(out.status.code(), Some(2));
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!all.contains(SECRET), "{all}");
    assert!(all.contains("upstream.api_key_env"), "{all}");
}

// ------------------------------------------------------------------ review fixes (round 1)

/// Verifies: REQ-CFG-010/AC1
#[test]
fn a_loopback_host_other_than_127_0_0_1_is_noted_not_dropped() {
    for host in ["localhost", "::1", "127.0.0.2"] {
        let (cfg, notes) = to_v2(&format!("host = \"{host}\"\n"), None).unwrap();
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("host:") && n.contains(host) && n.contains("127.0.0.1")),
            "{host}: {notes:?}"
        );
        assert_eq!(
            cfg.legacy.host.as_deref(),
            Some(host),
            "the daemon still reads it in memory"
        );
    }
    let (_, notes) = to_v2("host = \"127.0.0.1\"\n", None).unwrap();
    assert!(notes.iter().all(|n| !n.starts_with("host:")), "{notes:?}");
    // `config migrate` reports it too.
    let site = Site::new(|_| "host = \"localhost\"\n".to_string(), "");
    let report = site.migrate().unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.starts_with("host:") && n.contains("localhost"))
    );
}

/// One router.ini section the migration cannot represent, with a short name for the test.
const BAD_SECTIONS: &str = "\
[NoModel]\nctx-size = 1024\n\n\
[TildePath]\nmodel = ~/models/t.gguf\n\n\
[NoMmap]\nmodel = /m/n.gguf\nmlock = false\n\n\
[NegKey]\nmodel = /m/g.gguf\nno-jinja = true\n\n\
[Good]\nmodel = /m/good.gguf\nctx-size = 2048\n";

fn v1_with_ini(ini: &Path) -> String {
    format!(
        "control_port = 8765\nport = 8080\nrouter_ini = \"{}\"\n\n\
         [profiles.NegKey]\nmodel = \"/m/g.gguf\"\nest_vram_gb = 4.5\nest_ram_gb = 1.5\n",
        ini.display()
    )
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn an_ini_section_that_cannot_be_represented_never_fails_a_v1_load() {
    let site = Site::new(v1_with_ini, BAD_SECTIONS);
    let snap = site.snapshot();
    let loaded = config::load(Some(&site.config), ENV)
        .unwrap_or_else(|e| panic!("a v1 install must keep loading: {e}"));
    assert_eq!(loaded.version, SchemaVersion::V1);
    for section in ["NoModel", "TildePath", "NoMmap", "NegKey"] {
        let warned = loaded
            .notes
            .iter()
            .filter(|n| n.contains(&format!("[{section}]")) && n.contains("router.ini"))
            .count();
        assert_eq!(warned, 1, "one warning names {section}: {:?}", loaded.notes);
    }
    // The v1 entry stays exactly as P3 had it (model and est_*); the router still serves the
    // section from the file. A section that cannot be represented adds no profile.
    let p = &loaded.config.profiles["NegKey"];
    assert_eq!((p.est_vram_gb, p.est_ram_gb), (Some(4.5), Some(1.5)));
    assert!(p.params.is_empty() && p.extra_args.is_empty());
    for gone in ["NoModel", "TildePath", "NoMmap"] {
        assert!(!loaded.config.profiles.contains_key(gone), "{gone}");
    }
    assert_eq!(
        loaded.config.profiles["Good"].params["ctx_size"],
        toml::Value::Integer(2048)
    );
    assert!(
        loaded.config.legacy.router_ini.is_some(),
        "the file is still handed to the router"
    );
    assert_eq!(site.snapshot(), snap, "nothing written");

    // `config migrate` on the same files still refuses, precisely, and writes nothing.
    let e = site.migrate().unwrap_err();
    assert!(
        e.to_string().contains("router.ini") && e.line.is_some(),
        "{e}"
    );
    assert_eq!(site.snapshot(), snap);
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn a_router_ini_the_reader_cannot_parse_is_a_warning_on_load_and_an_error_on_migrate() {
    let site = Site::new(v1_with_ini, "[A]\nmodel = /m/a.gguf\njust-a-word\n");
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    assert!(
        loaded
            .notes
            .iter()
            .any(|n| n.contains("router.ini") && n.contains("key = value")),
        "{:?}",
        loaded.notes
    );
    assert!(loaded.config.profiles.contains_key("NegKey"));
    assert!(site.migrate().is_err());
}

/// Verifies: REQ-MIG-007/AC7
#[tokio::test]
async fn a_daemon_starts_on_a_v1_config_whose_router_ini_has_unrepresentable_sections() {
    let models = tempfile::tempdir().unwrap();
    let gguf = models.path().join("g.gguf");
    std::fs::write(&gguf, b"GGUF").unwrap();
    let ini_dir = tempfile::tempdir().unwrap();
    let ini = ini_dir.path().join("router.ini");
    std::fs::write(
        &ini,
        BAD_SECTIONS.replace("/m/g.gguf", &gguf.display().to_string()),
    )
    .unwrap();
    let d = common::DaemonProc::start_setsid(&format!(
        "router_ini = \"{}\"\n\n[profiles.NegKey]\nmodel = \"{}\"\nest_vram_gb = 4.5\nest_ram_gb = 1.5\n",
        ini.display(),
        gguf.display()
    ));
    assert_eq!(
        d.wait_healthz(std::time::Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let body: serde_json::Value = reqwest::get(d.url("/v1/models"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"NegKey"), "{body}");
    let log = d.log();
    assert!(
        log.contains("[NegKey]") && log.contains("[NoModel]"),
        "the warnings are logged: {log}"
    );
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn in_memory_router_profiles_carry_the_est_values_of_the_v1_entry() {
    let ini = "[A]\nmodel = /m/a.gguf\nctx-size = 4096\n\n[B]\nmodel = /m/b.gguf\n";
    let site = Site::new(
        |i| {
            format!(
                "control_port = 8765\nrouter_ini = \"{}\"\n\n[profiles.A]\nmodel = \"/m/a.gguf\"\nest_vram_gb = 7.5\nest_ram_gb = 2.0\n",
                i.display()
            )
        },
        ini,
    );
    let cfg = config::load(Some(&site.config), ENV).unwrap().config;
    let a = &cfg.profiles["A"];
    assert_eq!((a.est_vram_gb, a.est_ram_gb), (Some(7.5), Some(2.0)));
    assert_eq!(a.params["ctx_size"], toml::Value::Integer(4096));
    let b = &cfg.profiles["B"];
    assert_eq!(
        (b.est_vram_gb, b.est_ram_gb),
        (None, None),
        "no v1 entry, no invented estimate"
    );
}

// ------------------------------------------------------------------ review fixes (round 2)

const TOKEN: &str = "sk-SECRET123";

/// INI text whose problems all carry a token in the line or the value.
fn secret_ini_cases() -> Vec<(&'static str, String)> {
    vec![
        // A line with a secret-bearing key and no `=`: the parse error must not echo the value.
        (
            "bare line",
            format!("[A]\nmodel = /m/a.gguf\napi-key {TOKEN}\n"),
        ),
        // A header that never closes.
        (
            "open header",
            format!("[api-key {TOKEN}\nmodel = /m/a.gguf\n"),
        ),
        // A `no-*` registry negation that cannot be written back: the value is a token.
        (
            "no- key",
            format!("[A]\nmodel = /m/a.gguf\nno-jinja = {TOKEN}\n"),
        ),
        // A registry key with a bad value.
        (
            "bad value",
            format!("[A]\nmodel = /m/a.gguf\nctx-size = {TOKEN}\n"),
        ),
        // A duplicate of a secret-bearing key.
        (
            "duplicate",
            format!("[A]\nmodel = /m/a.gguf\napi-key = {TOKEN}\napi-key = {TOKEN}\n"),
        ),
    ]
}

/// Verifies: REQ-SEC-003/AC4, REQ-CFG-010/AC1
#[test]
fn ini_diagnostics_never_echo_a_value() {
    for (name, ini) in secret_ini_cases() {
        // Strict (config migrate): the error names the key or line, not the token.
        let e = to_v2("control_port = 8765\n", Some(&ini)).unwrap_err();
        assert!(!format!("{e} {e:?}").contains(TOKEN), "{name}: {e}");
        // Lenient (load): the warning does not either.
        let v1c = v1("control_port = 8765\n");
        let (_, notes) = migrate::to_v2_lenient(
            &v1c,
            Path::new("/cfg/config.toml"),
            Some(RouterIni {
                text: &ini,
                path: Path::new("/cfg/router.ini"),
            }),
        )
        .unwrap();
        assert!(
            notes.iter().any(|n| n.contains("router.ini")),
            "{name}: {notes:?}"
        );
        assert!(
            notes.iter().all(|n| !n.contains(TOKEN)),
            "{name}: {notes:?}"
        );
        // config migrate on real files.
        let site = Site::new(
            |i| {
                format!(
                    "control_port = 8765\nllama_server = \"/x/ls\"\nrouter_ini = \"{}\"\n",
                    i.display()
                )
            },
            &ini,
        );
        let e = site.migrate().unwrap_err();
        assert!(!format!("{e} {e:?}").contains(TOKEN), "{name}: {e}");
    }
    // A line that cannot be read is found by its number.
    let e = to_v2("control_port = 8765\n", Some(&secret_ini_cases()[0].1)).unwrap_err();
    assert_eq!(e.line, Some(3), "{e}");
    let e = to_v2("control_port = 8765\n", Some(&secret_ini_cases()[2].1)).unwrap_err();
    assert!(e.to_string().contains("no-jinja"), "{e}");
}

/// Verifies: REQ-SEC-003/AC4
#[tokio::test]
async fn the_daemon_log_never_holds_an_ini_value() {
    let models = tempfile::tempdir().unwrap();
    let gguf = models.path().join("a.gguf");
    std::fs::write(&gguf, b"GGUF").unwrap();
    let ini_dir = tempfile::tempdir().unwrap();
    let ini = ini_dir.path().join("router.ini");
    let text = format!(
        "[S1]\nmodel = /m/a.gguf\nno-jinja = {TOKEN}\n\n[S2]\nmodel = /m/a.gguf\nctx-size = {TOKEN}\n"
    );
    std::fs::write(&ini, text).unwrap();
    let d = common::DaemonProc::start_setsid(&format!(
        "router_ini = \"{}\"\n\n[profiles.A]\nmodel = \"{}\"\n",
        ini.display(),
        gguf.display()
    ));
    assert_eq!(
        d.wait_healthz(std::time::Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let log = d.log();
    assert!(
        log.contains("[S1]") && log.contains("no-jinja") && log.contains("[S2]"),
        "{log}"
    );
    assert!(!log.contains(TOKEN), "{log}");
}

/// Verifies: REQ-CFG-009/AC2
#[test]
fn case_only_duplicate_sections_fail_the_load_naming_both() {
    let site = Site::new(
        |ini| format!("control_port = 8765\nrouter_ini = \"{}\"\n", ini.display()),
        "[Qwen]\nmodel = /m/a.gguf\n\n[qwen]\nmodel = /m/b.gguf\n",
    );
    let e = config::load(Some(&site.config), ENV)
        .unwrap_err()
        .to_string();
    assert!(e.contains("`Qwen`") && e.contains("`qwen`"), "{e}");
}

// ------------------------------------------------------------------ sampler keys (I-3)

const SAMPLERS: &str = "[S]\nmodel = /m/s.gguf\nctx-size = 2048\ntemp = 0.7\ntop-p = 0.9\n\
                        s = 1\nstop-timeout = 30\n";

/// The help of the captured upstream build: a router.
fn upstream_caps() -> lazyllama::runtime::capability::CapabilitySet {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a"
    );
    let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).unwrap();
    lazyllama::runtime::capability::from_help(&read("help.txt"), &read("version.txt"))
}

/// A sampler key is left out with a note, and the rest of the section is as written.
#[test]
fn migrate_leaves_out_sampler_keys_and_says_so() {
    let site = Site::new(v1_text, SAMPLERS);
    let report = site.migrate().unwrap();
    for key in ["temp", "top-p", "s"] {
        let said = report.notes.iter().any(|n| {
            n.starts_with(&format!("[S] {key}:")) && n.contains("sampler") && n.contains("request")
        });
        assert!(said, "no note for {key}: {:?}", report.notes);
    }
    let cfg = config::load(Some(&site.config), ENV).unwrap().config;
    let mut want = parse_ini(SAMPLERS);
    for key in ["temp", "top-p", "s"] {
        want.get_mut("S").unwrap().remove(key);
    }
    let got = parse_ini(&generated_preset(&cfg, "default"));
    assert_eq!(got["S"], want["S"], "every other key is kept");
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn a_v1_profile_with_a_sampler_key_stays_usable_in_router_mode() {
    let site = Site::new(v1_with_ini, SAMPLERS);
    let loaded = config::load(Some(&site.config), ENV).unwrap();
    let p = &loaded.config.profiles["S"];
    let mode = lazyllama::runtime::validate::ServeMode::Router;
    lazyllama::runtime::validate::profile(p, &upstream_caps(), mode)
        .unwrap_or_else(|e| panic!("the router serves it from the INI: {e}"));
}

/// A v2 config over a fake runtime with the help of `fixture`, its profile with a sampler.
fn check_site(help: &str) -> Site {
    check_site_with(help, "", "extra_args = [\"--temp\", \"0.7\"]\n")
}

fn check_site_with(help: &str, runtime_keys: &str, profile_keys: &str) -> Site {
    let (runtime_keys, profile_keys) = (runtime_keys.to_string(), profile_keys.to_string());
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/runtimes");
    let server = common::runtime_rig::fake_bin().display().to_string();
    let help = help.to_string();
    Site::new(
        move |_| {
            format!(
                "schema_version = 2\n\n[daemon]\ndefault_runtime = \"r\"\n\n\
                 [security]\nrequire_auth = false\n\n\
                 [runtimes.r]\ntype = \"llama.cpp\"\nserver = \"{server}\"\n\
                 env = {{ FAKE_HELP_FIXTURE = \"{help}\", \
                 FAKE_VERSION_FIXTURE = \"{fixtures}/fake-a/version.txt\" }}\n{runtime_keys}\n\
                 [profiles.S]\nruntime = \"r\"\nmodel = \"/m/s.gguf\"\n{profile_keys}"
            )
        },
        "",
    )
}

#[test]
fn config_check_refuses_a_sampler_flag_on_a_router() {
    let help = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/fake-a/help.txt"
    );
    let out = cli(&check_site(help), &["config", "check"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{said}");
    for part in ["profiles.S.extra_args", "--temp", "sampler"] {
        assert!(said.contains(part), "{part}: {said}");
    }
}

/// A server with no router takes samplers on its command line (REQ-RT-008/AC3).
#[test]
fn config_check_accepts_a_sampler_flag_without_a_router() {
    let dir = tempfile::tempdir().unwrap();
    let help = dir.path().join("help.txt");
    let all = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/fake-a/help.txt"
    ))
    .unwrap();
    let single: Vec<&str> = all.lines().filter(|l| !l.contains("--models-")).collect();
    std::fs::write(&help, single.join("\n")).unwrap();
    let out = cli(
        &check_site(&help.display().to_string()),
        &["config", "check"],
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{said}");
}

/// Verifies: REQ-RT-008/AC3
///
/// `config check` judges the runtime's `preset_globals` as a start does: a sampler key, under
/// its plain or env name, is refused. A key that only is not listed passes, as at start.
#[test]
fn config_check_refuses_a_sampler_preset_global_as_a_start_does() {
    let help = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a/help.txt"
    );
    let check = |key: &str| {
        let globals = format!("preset_globals = {{ {key} = \"3\" }}\n");
        let out = cli(&check_site_with(help, &globals, ""), &["config", "check"]);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for key in ["temp", "LLAMA_ARG_TOP_K"] {
        let (code, said) = check(key);
        assert_eq!(code, Some(2), "{key}: {said}");
        for part in ["runtimes.r.preset_globals", key, "sampler"] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }
    for key in ["ngl", "no-such-option"] {
        let (code, said) = check(key);
        assert_eq!(code, Some(0), "{key}: {said}");
    }
}

/// Verifies: REQ-RT-008/AC2
///
/// With a router and without one. Neither the next token nor the effective config is printed.
#[test]
fn config_check_refuses_a_flag_after_a_credential_flag() {
    let help = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a/help.txt"
    );
    let dir = tempfile::tempdir().unwrap();
    let single = dir.path().join("help.txt");
    let all = std::fs::read_to_string(help).unwrap();
    let lines: Vec<&str> = all.lines().filter(|l| !l.contains("--models-")).collect();
    std::fs::write(&single, lines.join("\n")).unwrap();
    for help in [help.to_string(), single.display().to_string()] {
        let keys = "extra_args = [\"--api-key\", \"-s3cretvalue\"]\n";
        let out = cli(&check_site_with(&help, "", keys), &["config", "check"]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{said}");
        for part in ["profiles.S.extra_args", "--api-key", "its own API key"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(!said.contains("s3cret"), "{said}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("s3cret"));
    }
}

// ------------------------------------------------------------------ [*] keys (I-4)

const GLOBALS: &str = "[*]\ntemp = 0.7\nmoe-cache-slots = 8\nthreads = 7\n\n\
                       [S]\nmodel = @DIR@/s.gguf\nctx-size = 2048\n";

/// A v1 site with real files: the fake runtime with the captured upstream help, and a model.
fn globals_site() -> (Site, tempfile::TempDir) {
    let files = tempfile::tempdir().unwrap();
    let server = files.path().join("llama-server");
    std::fs::copy(common::runtime_rig::fake_bin(), &server).unwrap();
    let help = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a/help.txt"
    );
    std::fs::copy(help, files.path().join("llama-server.help.txt")).unwrap();
    std::fs::write(files.path().join("s.gguf"), b"GGUF").unwrap();
    let ini = GLOBALS.replace("@DIR@", &files.path().display().to_string());
    let server = server.display().to_string();
    let site = Site::new(
        move |ini| v1_text(ini).replace("/opt/rt/llama-server", &server),
        &ini,
    );
    (site, files)
}

#[test]
fn migrate_reports_the_global_keys_that_would_be_refused() {
    let (site, _files) = globals_site();
    let out = cli(&site, &["config", "migrate"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{said}");
    let note = |key: &str| {
        said.lines()
            .find(|l| l.starts_with(&format!("note: [*] {key}:")))
            .unwrap_or_else(|| panic!("no note for {key}: {said}"))
            .to_string()
    };
    assert!(note("temp").contains("sampler"), "{said}");
    assert!(note("moe-cache-slots").contains("not listed"), "{said}");
    assert!(!said.contains("[*] threads"), "{said}");
    let cfg = config::load(Some(&site.config), ENV).unwrap().config;
    let globals = &cfg.runtimes["default"].preset_globals;
    assert!(!globals.contains_key("temp"), "{globals:?}");
    assert_eq!(globals["threads"], "7");
    assert_eq!(globals["moe-cache-slots"], "8", "reported, not dropped");
}

/// Verifies: REQ-MIG-007/AC7
#[test]
fn a_v1_config_with_such_global_keys_still_loads_and_its_profile_is_usable() {
    let (site, _files) = globals_site();
    let cfg = config::load(Some(&site.config), ENV).unwrap().config;
    let caps = upstream_caps();
    let def = cfg.runtimes.get("default");
    lazyllama::runtime::validate::availability(&cfg.profiles["S"], def, &caps)
        .unwrap_or_else(|e| panic!("the router reads its own INI: {}", e.reason));
}

/// Verifies: REQ-SEC-003/AC3, REQ-CFG-012/AC1
///
/// A secret of the router INI is refused where it stands: the file, the line, the section and
/// the key. Nothing is written.
#[test]
fn a_secret_in_the_router_ini_is_named_where_it_stands() {
    for (ini, at) in [
        (
            "[B]\nmodel = /m/b.gguf\nhf-token = hf_PLANTED\n",
            "[B] hf-token",
        ),
        (
            "[*]\napi-key = hf_PLANTED\n[B]\nmodel = /m/b.gguf\n",
            "[*] api-key",
        ),
    ] {
        let site = Site::new(v1_text, ini);
        let snap = site.snapshot();
        let e = site.migrate().unwrap_err();
        let said = e.to_string();
        assert!(
            said.starts_with(&format!("{}:", site.ini.display())),
            "{said}"
        );
        assert_eq!(e.key, at, "{said}");
        assert!(e.line.is_some() && !said.contains("PLANTED"), "{said}");
        assert_eq!(site.snapshot(), snap, "{said}");
    }
}

/// Verifies: REQ-CFG-003/AC2
///
/// The diagnostics of a v1 file and of its router INI name the value found.
#[test]
fn a_v1_diagnostic_names_the_value_found() {
    for (config, found) in [
        ("port = \"eighty\"\n", "string \"eighty\""),
        ("router_base = \"ftp://h\"\n", "ftp://h"),
        ("host = \"box.LAN\"\n", "box.LAN"),
        ("preload_profile = \"no such\"\n", "no such"),
    ] {
        // through the loader, which knows where the key stands
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("config.toml");
        std::fs::write(&path, config).unwrap();
        let e = lazyllama::config::load(Some(&path), ENV)
            .map(drop)
            .unwrap_err();
        assert!(e.found.contains(found), "{config}: {e}");
        assert!(e.line == Some(1) && e.col.is_some(), "{config}: {e}");
    }
    let e = to_v2("", Some("[B]\nmodel = $HOME/b.gguf\n"))
        .map(drop)
        .unwrap_err();
    assert!(e.found.contains("$HOME/b.gguf"), "{e}");
}

/// Verifies: REQ-SEC-006/AC1, REQ-CFG-003/AC2
///
/// A value that can be a secret, by its place or by its form, is not said.
#[test]
fn a_v1_diagnostic_hides_a_value_that_can_be_a_secret() {
    for config in [
        "control_token = [\"ZZPLANTED\"]\n",
        "router_base = \"ftp://u:ZZPLANTED@h\"\n",
        "host = \"u:ZZPLANTED@h\"\n",
        "port = \"--api-key ZZPLANTED\"\n",
    ] {
        let e = v1_error(config);
        assert!(!format!("{e} {e:?}").contains("PLANTED"), "{config}: {e}");
    }
    for ini in [
        "--api-key ZZPLANTED\n",
        "api-key ZZPLANTED\n",
        "[B]\nmodel = /m\n--hf-token ZZPLANTED = 1\n",
    ] {
        let e = to_v2("", Some(ini)).map(drop).expect_err(ini);
        assert!(!format!("{e} {e:?}").contains("PLANTED"), "{ini:?}: {e}");
    }
}

/// Verifies: REQ-SEC-006/AC1
///
/// A line of the router INI that cannot be read is named by its number only.
#[test]
fn an_unreadable_ini_line_is_named_by_its_number_only() {
    for bad in [
        "ZZPLANTED",
        "passwd ZZPLANTED",
        "[ZZPLANTED",
        "ZZPLANTED word = 1",
        "-ZZPLANTED = 1",
    ] {
        let ini = format!("[B]\nmodel = /m\n{bad}\n");
        let e = to_v2("", Some(&ini)).map(drop).expect_err(bad);
        assert!(!format!("{e} {e:?}").contains("PLANTED"), "{bad}: {e}");
        assert_eq!(e.line, Some(3), "{bad}: {e}");
    }
}

fn v1_error(config: &str) -> ConfigError {
    lazyllama::config::parse(config, Path::new("/cfg/config.toml"), ENV)
        .and_then(|c| migrate::to_v2(&c, Path::new("/cfg/config.toml"), None).map(drop))
        .expect_err(config)
}
