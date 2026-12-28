//! T4.17: `examples/` against the real loader.
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
use lazyllama::config::{self, ConfigV2, SchemaVersion};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn no_env(k: &str) -> Option<String> {
    (k == "HOME").then(|| "/h".to_string())
}

fn toml_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            toml_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "toml") {
            out.push(p);
        }
    }
}

/// The three example profiles, loaded as `profiles/<id>.toml` next to a config that defines
/// only the runtime they name.
fn load_profiles() -> ConfigV2 {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        "schema_version = 2\n[runtimes.codacus-stable]\ntype = \"llama.cpp\"\nserver = \"/opt/llama-server\"\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("profiles")).unwrap();
    for entry in std::fs::read_dir(root().join("examples/profiles")).expect("examples/profiles") {
        let from = entry.unwrap().path();
        std::fs::copy(
            &from,
            dir.path().join("profiles").join(from.file_name().unwrap()),
        )
        .unwrap();
    }
    config::load(Some(&config), &no_env).unwrap().config
}

/// Verifies: REQ-DOC-004/AC1, REQ-PROF-004/AC1
#[test]
fn examples_validate() {
    let cfg = load_profiles();
    let ids: Vec<&str> = cfg.profiles.keys().map(String::as_str).collect();
    assert_eq!(ids, ["qwen36-agent", "qwen36-long", "qwen36-safe"]);
    let model = Path::new("/h/ai-models/Qwen3.6-35B-A3B-UD-Q4_K_M.gguf");
    let int = |id: &str, key: &str| {
        cfg.profiles[id]
            .params
            .get(key)
            .and_then(|v| v.as_integer())
    };
    for (id, ctx) in [("safe", 16384), ("agent", 32768), ("long", 65536)] {
        let id = format!("qwen36-{id}");
        let p = &cfg.profiles[&id];
        assert_eq!(
            (p.runtime.as_str(), p.model.as_path()),
            ("codacus-stable", model)
        );
        assert!(
            p.serve && p.est_vram_gb.is_none() && p.est_ram_gb.is_none(),
            "{id}"
        );
        assert!(p.extra_args.is_empty() && p.process_env.is_empty(), "{id}");
        assert_eq!(int(&id, "ctx_size"), Some(ctx), "{id}");
    }
    let flash = |id: &str| cfg.profiles[id].params.get("flash_attention")?.as_str();
    assert_eq!(int("qwen36-safe", "ngl"), Some(99));
    assert_eq!(int("qwen36-safe", "n_cpu_moe"), Some(26));
    assert_eq!(int("qwen36-agent", "n_cpu_moe"), Some(99));
    assert_eq!(int("qwen36-agent", "ngl"), Some(99));
    assert_eq!(flash("qwen36-safe"), Some("on"));
    assert_eq!(flash("qwen36-agent"), Some("on"));
    let keys = |id: &str| cfg.profiles[id].params.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys("qwen36-safe"),
        ["ctx_size", "flash_attention", "n_cpu_moe", "ngl"]
    );
    assert_eq!(
        keys("qwen36-agent"),
        ["ctx_size", "flash_attention", "n_cpu_moe", "ngl"]
    );
    assert_eq!(keys("qwen36-long"), ["ctx_size"]);
}

/// Verifies: REQ-DOC-004/AC1
#[test]
fn every_other_v2_example_config_loads() {
    let mut files = Vec::new();
    toml_files(&root().join("examples"), &mut files);
    let configs: Vec<_> = files
        .iter()
        .filter(|p| {
            std::fs::read_to_string(p)
                .unwrap()
                .contains("\nschema_version = 2")
        })
        .collect();
    assert_eq!(configs, [&root().join("examples/config/config.toml")]);
    let loaded = config::load(Some(configs[0]), &no_env).unwrap();
    assert_eq!(loaded.version, SchemaVersion::V2);
    let cfg = loaded.config;
    assert_eq!(cfg.daemon.default_runtime.as_deref(), Some("main"));
    assert_eq!(cfg.daemon.fallback_profile.as_deref(), Some("Fast"));
    assert_eq!(
        cfg.profiles["Fast"].params["ctx_size"].as_integer(),
        Some(4096)
    );
    assert_eq!(cfg.security.keys[0].label, "opencode");
}

/// Verifies: REQ-PROF-004/AC1
#[test]
fn the_example_profiles_are_not_compiled_in() {
    let mut stack = vec![root().join("src")];
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            stack.extend(std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()));
        } else {
            let text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).to_lowercase();
            assert!(!text.contains("qwen36"), "{}", p.display());
        }
    }
}

/// Verifies: REQ-DOC-004/AC1
///
/// The example config and the example profiles work together as written: copied side by side
/// they load, and each profile's runtime is one that the config defines.
#[test]
fn the_example_profiles_load_with_the_example_config() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::copy(root().join("examples/config/config.toml"), &config).unwrap();
    std::fs::create_dir(dir.path().join("profiles")).unwrap();
    for entry in std::fs::read_dir(root().join("examples/profiles")).unwrap() {
        let from = entry.unwrap().path();
        let to = dir.path().join("profiles").join(from.file_name().unwrap());
        std::fs::copy(&from, to).unwrap();
    }
    let cfg = config::load(Some(&config), &no_env).unwrap().config;
    for (id, p) in &cfg.profiles {
        assert!(cfg.runtimes.contains_key(&p.runtime), "{id}: {}", p.runtime);
    }
}
