//! G4: a v1 config keeps working untouched, and `config migrate` loses nothing: the preset
//! generated from the migrated v2 file equals the operator's router INI (REQ-CFG-010/AC2,
//! AC3; REQ-MIG-007/AC1, AC7).

use std::path::{Path, PathBuf};

use crate::g4_site::{G4Site, RtDir, gguf, parse_ini, q, qp};

const KNOWN_GOOD: &str = include_str!("../fixtures/router/known-good.ini");

/// A v1 install: the operator's router INI (`known-good.ini` with `${MODELS_DIR}` and
/// `${HOME}` filled in and its model files created), a v1 config naming the same models as
/// profiles, and one fake runtime that finds its scenario beside its binary.
pub struct V1Install {
    pub site: G4Site,
    pub rt: RtDir,
    pub ini: PathBuf,
    pub ini_text: String,
    pub v1_config: String,
}

pub fn v1_install(tag: &str) -> V1Install {
    let site = G4Site::new(tag);
    let root = site.root().to_path_buf();
    let models_dir = root.join("ai-models");
    let ini_text = KNOWN_GOOD
        .replace("${MODELS_DIR}", &models_dir.display().to_string())
        .replace("${HOME}", &root.display().to_string());
    let sections = parse_ini(&ini_text);
    let mut profiles = String::new();
    for (name, keys) in &sections {
        let Some(model) = keys.get("model") else {
            continue;
        };
        gguf(Path::new(model));
        profiles.push_str(&format!(
            "[profiles.{}]\nmodel = {}\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n\n",
            q(name),
            q(model)
        ));
    }
    assert!(
        !profiles.is_empty(),
        "known-good.ini has no section with a model key"
    );
    let ini = root.join("router.ini");
    std::fs::write(&ini, &ini_text).expect("write router.ini");
    let ids: Vec<&str> = sections
        .keys()
        .filter(|k| k.as_str() != "*")
        .map(String::as_str)
        .collect();
    let rt = RtDir::new(&root, "rt-v1", "fake-a", false, &ids).into_sidecar();
    let v1_config = format!(
        "control_port = {}\nport = {}\nllama_server = {}\nrouter_ini = {}\n\
         runtime_process_mode = \"managed\"\n\n{profiles}",
        site.control_port,
        site.upstream_port,
        qp(&rt.server),
        qp(&ini)
    );
    site.write_config(&v1_config);
    V1Install {
        site,
        rt,
        ini,
        ini_text,
        v1_config,
    }
}

fn files_beside(config: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(config.parent().expect("config dir"))
        .expect("read config dir")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Step 3 of the migration test (REQ-MIG-007/AC1, AC7; REQ-CFG-005/AC1; REQ-CFG-010/AC3).
///
/// A separate v1 install, never migrated: its file (no `schema_version`) starts the daemon.
/// Loading converts it in memory only: the file is byte-identical afterwards, nothing new
/// appears beside it, and a chat request whose `model` is the profile name `A_STD` is served.
async fn unmigrated_v1_config_is_served_and_not_rewritten() {
    let v1 = v1_install("g4v1");
    let before = v1.site.config_bytes();
    let names_before = files_beside(&v1.site.config);
    let daemon = v1.site.launch(&[]).await;
    v1.rt.wait_main_starts(1, "v1 daemon").await;

    let (code, body) = daemon.chat("A_STD", false).await;
    let text = String::from_utf8_lossy(&body);
    assert_eq!(
        code,
        200,
        "chat for the v1 profile A_STD: {text}\n{}",
        daemon.logs()
    );
    assert!(
        text.contains("alphabetagamma"),
        "the fake's reply is missing: {text}"
    );
    assert!(
        v1.rt
            .requests("/v1/chat/completions")
            .iter()
            .any(|r| r["body"].as_str().unwrap_or("").contains("A_STD")),
        "the runtime did not receive the request for A_STD"
    );
    assert_eq!(
        v1.site.config_bytes(),
        before,
        "the v1 config file was rewritten"
    );
    assert_eq!(
        files_beside(&v1.site.config),
        names_before,
        "a file appeared beside (or vanished from) the v1 config"
    );
}

/// Verifies: REQ-CFG-010/AC1, REQ-CFG-010/AC2, REQ-CFG-010/AC3, REQ-MIG-007/AC1, REQ-MIG-007/AC7
///
/// 1. `config migrate --router-ini` exits 0, the file now says `schema_version = 2`, every
///    router section is a profile (case kept), and a backup of the v1 bytes sits beside it;
/// 2. the daemon started on the migrated file runs its runtime with a generated preset
///    (`--models-preset`) that parses to the same sections and key/values as `known-good.ini`;
/// 3. a second, never-migrated v1 install starts a daemon, its file stays byte-identical, and a
///    chat request with `"model":"A_STD"` is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_migrated_config_generates_a_preset_equal_to_the_original_ini() {
    let v1 = v1_install("g4mig");
    let original = parse_ini(&v1.ini_text);
    let ini = v1.ini.display().to_string();

    // 1
    let out = v1
        .site
        .cli(&["config", "migrate", "--router-ini", &ini])
        .await;
    assert_eq!(out.code(), Some(0), "config migrate: {}", out.text());
    let text = String::from_utf8(v1.site.config_bytes()).expect("migrated config is UTF-8");
    let doc: toml::Table = text
        .parse()
        .unwrap_or_else(|e| panic!("the migrated config is not TOML ({e}):\n{text}"));
    assert_eq!(
        doc.get("schema_version").and_then(toml::Value::as_integer),
        Some(2),
        "the migrated file lacks schema_version = 2:\n{text}"
    );
    let profiles = doc
        .get("profiles")
        .and_then(toml::Value::as_table)
        .unwrap_or_else(|| panic!("the migrated file has no [profiles]:\n{text}"));
    for section in original.keys().filter(|k| k.as_str() != "*") {
        assert!(
            profiles.contains_key(section),
            "router section [{section}] is not a profile (case kept) in:\n{text}"
        );
    }
    let backup_exists = files_beside(&v1.site.config).iter().any(|name| {
        name != "config.toml"
            && name.starts_with("config.toml")
            && std::fs::read(v1.site.config.with_file_name(name)).ok()
                == Some(v1.v1_config.clone().into_bytes())
    });
    assert!(
        backup_exists,
        "no backup of the v1 file (same bytes) beside it: {:?}",
        files_beside(&v1.site.config)
    );

    // 2
    let daemon = v1.site.launch(&[]).await;
    let starts = v1
        .rt
        .wait_main_starts(1, "daemon on the migrated config")
        .await;
    let argv = &starts[0].1;
    let preset = argv
        .windows(2)
        .find(|w| w[0] == "--models-preset")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(|| panic!("the runtime was not started with --models-preset: {argv:?}"));
    let generated = std::fs::read_to_string(&preset)
        .unwrap_or_else(|e| panic!("cannot read the generated preset {}: {e}", preset.display()));
    assert!(
        preset.starts_with(v1.site.state_dir()),
        "the preset {} is not under $XDG_STATE_HOME ({})",
        preset.display(),
        v1.site.state_dir().display()
    );
    assert_eq!(
        parse_ini(&generated),
        original,
        "the generated preset differs from known-good.ini.\n--- generated ---\n{generated}"
    );
    drop(daemon);

    // 3
    unmigrated_v1_config_is_served_and_not_rewritten().await;
}
