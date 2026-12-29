//! `lazyllama config check` (REQ-CFG-013): validate, print the effective config with secrets
//! redacted, start nothing.
use super::output::{Exit, outln};
use crate::config::{self, ConfigV1, ConfigV2, SchemaVersion, literal_secret};
use crate::runtime::capability::{self, CapabilitySet};
use crate::runtime::{extra_args, resolved, validate};
use serde_json::{Map, Value, json};
use std::path::Path;

const REDACTED: &str = "***";

/// Validate the config at `flag` (or the default path) and print it; exit 0 valid, 2 invalid.
pub async fn run(flag: Option<&Path>, json_out: bool) -> Exit {
    let env = |k: &str| std::env::var(k).ok();
    let loaded = match config::load(flag, &env) {
        Ok(l) => l,
        Err(e) => return invalid(&e.to_string(), json_out),
    };
    let mut notes = Vec::new();
    if let Err(e) = config::resolve_control_token_v2(&loaded.config, &loaded.path, &env, &mut notes)
    {
        return invalid(&e.to_string(), json_out);
    }
    if let Err(e) = check_upstream_source(&loaded.config, &loaded.path, &env) {
        return invalid(&e.to_string(), json_out);
    }
    if let Err(e) = check_credential_flags(&loaded.config, &loaded.path) {
        return invalid(&e.to_string(), json_out);
    }
    // a v1 file's sampler keys are dropped by the conversion: the router reads its own INI
    if loaded.version == SchemaVersion::V2
        && let Err(e) = check_samplers(&loaded.config, &loaded.path).await
    {
        return invalid(&e.to_string(), json_out);
    }
    // A v1 file prints as written, plus the v2 config it converts to in memory (nothing is
    // written; REQ-MIG-007/AC7). A v2 file prints as v2.
    let mut in_memory_v2 = redacted(&loaded.config);
    let unconfirmed = hide_unconfirmed(&loaded.config, &mut in_memory_v2).await;
    let (effective, migrated) = match loaded.version {
        SchemaVersion::V2 => (in_memory_v2, None),
        SchemaVersion::V1 => match v1_effective(&loaded.path, &env) {
            Ok(v1) => (v1, Some(in_memory_v2)),
            Err(e) => return invalid(&e, json_out),
        },
    };
    if json_out {
        let mut out = json!({
            "valid": true,
            "path": loaded.path.display().to_string(),
            "source": loaded.source.label(),
            "config": effective,
        });
        if let Some(v2) = migrated {
            out["v2"] = v2;
        }
        if unconfirmed {
            out["note"] = json!(UNCONFIRMED);
        }
        outln(out);
        return Exit::Ok;
    }
    outln(format!(
        "# valid: {} ({})",
        loaded.path.display(),
        loaded.source.label()
    ));
    if unconfirmed {
        outln(format!("# {UNCONFIRMED}"));
    }
    match toml::to_string_pretty(&effective) {
        Ok(text) => super::output::out(&text),
        Err(e) => {
            eprintln!("lazyllama: cannot render the effective config: {e}");
            return Exit::Error;
        }
    }
    if let Some(v2) = migrated {
        outln("\n# schema v1 is deprecated; this is the v2 config it converts to in memory");
        match toml::to_string_pretty(&v2) {
            Ok(text) => super::output::out(&text),
            Err(e) => {
                eprintln!("lazyllama: cannot render the v2 config: {e}");
                return Exit::Error;
            }
        }
    }
    Exit::Ok
}

/// An `extra_args` flag that a start refuses whatever the runtime: see `extra_args::refused`.
fn check_credential_flags(cfg: &ConfigV2, path: &Path) -> Result<(), Box<config::ConfigError>> {
    for (id, p) in &cfg.profiles {
        if let Some((flag, why)) = extra_args::refused(&p.extra_args, None) {
            return Err(Box::new(config::ConfigError::at(
                path,
                &format!("profiles.{id}.extra_args"),
                &format!("a credential flag that {why}"),
                Some(extra_args::flag_name(flag))
                    .filter(|f| extra_args::known_flag(f))
                    .map_or_else(|| "a credential flag".to_string(), str::to_string),
            )));
        }
    }
    Ok(())
}

/// A sampler setting is refused for a router, which ignores it (REQ-RT-008/AC3): as a flag
/// in a profile's `extra_args` and as a key of a runtime's `preset_globals`. A runtime whose
/// `--help` shows no router takes it on its command line; one that cannot be probed is judged
/// as a router.
async fn check_samplers(cfg: &ConfigV2, path: &Path) -> Result<(), Box<config::ConfigError>> {
    let refused = |at: String, what: &str, found: &str| {
        Box::new(config::ConfigError::at(
            path,
            &at,
            &format!("no sampler {what}: {}", validate::SAMPLER_IGNORED),
            found.to_string(),
        ))
    };
    for (id, p) in &cfg.profiles {
        let Some(flag) = validate::sampler_flags(&p.extra_args).first().copied() else {
            continue;
        };
        if has_router(cfg, &p.runtime).await {
            return Err(refused(format!("profiles.{id}.extra_args"), "flag", flag));
        }
    }
    for (id, def) in cfg
        .runtimes
        .iter()
        .filter(|(_, d)| !d.preset_globals.is_empty())
    {
        // the help names the env spellings of a key
        let caps = match probed(cfg, id).await {
            Ok(caps) if !caps.has("native_router") => continue,
            Ok(caps) => caps,
            Err(_) => CapabilitySet::default(),
        };
        let keys = &mut def.preset_globals.keys();
        if let Some(key) = keys.find(|k| validate::sampler_key(k, &caps).is_some()) {
            return Err(refused(format!("runtimes.{id}.preset_globals"), "key", key));
        }
    }
    Ok(())
}

async fn has_router(cfg: &ConfigV2, runtime: &str) -> bool {
    probed(cfg, runtime)
        .await
        .map_or(true, |caps| caps.has("native_router"))
}

/// What `--help` and `--version` of `runtime`'s server say, with its overrides.
pub(super) async fn probed(cfg: &ConfigV2, runtime: &str) -> Result<CapabilitySet, String> {
    let def = cfg.runtimes.get(runtime).ok_or("no such runtime")?;
    let daemon_env = crate::runtime::env::daemon_env();
    let (env, _) =
        resolved::effective_env(cfg, &daemon_env, runtime, None).map_err(|e| e.to_string())?;
    let mut caps = capability::probe(&def.server, &env, None, None)
        .await
        .map_err(|e| e.to_string())?;
    caps.apply_overrides(&def.capability_overrides)
        .map_err(|e| e.to_string())?;
    Ok(caps)
}

/// External mode: one source for the router's key, and a private key file. A variable is read
/// by the daemon alone, so this command does not need it.
fn check_upstream_source(
    cfg: &ConfigV2,
    path: &Path,
    env: config::Env,
) -> Result<(), Box<config::ConfigError>> {
    let managed = matches!(
        crate::runtime::effective_mode(cfg, "").0,
        crate::runtime::Mode::Managed { .. }
    );
    let only_a_variable = cfg.upstream.api_key_env.is_some()
        && cfg.upstream.api_key_file.is_none()
        && cfg.legacy.infer_bearer.is_none();
    if !managed && !only_a_variable {
        config::resolve_upstream_key(cfg, path, env, &mut Vec::new()).map_err(Box::new)?;
    }
    Ok(())
}

/// The v1 file as written, redacted. The loader already accepted it, so this parse succeeds.
fn v1_effective(path: &Path, env: config::Env) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let v1 = config::parse(&text, path, env).map_err(|e| e.to_string())?;
    Ok(redacted_v1(&v1))
}

fn redacted_v1(cfg: &ConfigV1) -> Value {
    let mut clean = cfg.clone();
    for secret in [&mut clean.control_token, &mut clean.infer_bearer] {
        if secret.is_some() {
            *secret = Some(REDACTED.to_string());
        }
    }
    drop_nulls(serde_json::to_value(&clean).unwrap_or(Value::Null))
}

fn invalid(diagnostic: &str, json_out: bool) -> Exit {
    if json_out {
        outln(json!({ "valid": false, "error": diagnostic }));
    } else {
        eprintln!("lazyllama: invalid config (CONFIG_INVALID)\n{diagnostic}");
    }
    Exit::Usage
}

/// The effective config as JSON: unset keys dropped, every secret value replaced by `***`.
fn redacted(cfg: &ConfigV2) -> Value {
    let mut clean = cfg.clone();
    for p in clean.profiles.values_mut() {
        p.extra_args = extra_args::shown(&p.extra_args, None);
    }
    let hide = |table: &mut std::collections::BTreeMap<String, String>| {
        for (key, value) in table {
            if literal_secret(key, value) {
                *value = REDACTED.to_string();
            }
        }
    };
    for r in clean.runtimes.values_mut() {
        hide(&mut r.env);
        hide(&mut r.preset_globals);
        for (key, value) in &mut r.preset_globals {
            if extra_args::hidden(key, None) {
                *value = REDACTED.to_string();
            }
        }
    }
    for p in clean.profiles.values_mut() {
        hide(&mut p.process_env);
    }
    for h in clean.helpers.values_mut() {
        hide(&mut h.process_env);
    }
    for secret in [
        &mut clean.legacy.control_token,
        &mut clean.legacy.infer_bearer,
    ] {
        if secret.is_some() {
            *secret = Some(REDACTED.to_string());
        }
    }
    drop_nulls(serde_json::to_value(&clean).unwrap_or(Value::Null))
}

const UNCONFIRMED: &str = "a value after an extra_args flag that LazyLlama cannot confirm \
     (no help of its runtime lists it) is hidden";

/// A flag that neither the runtime's help nor LazyLlama knows can be a mistyped credential
/// flag: what follows it is hidden. `true` when something was.
async fn hide_unconfirmed(cfg: &ConfigV2, shown: &mut Value) -> bool {
    let mut hidden = false;
    for (id, p) in &cfg.profiles {
        let args = extra_args::split(&p.extra_args, None);
        let unknown = |f: &str| extra_args::is_flag(f) && !extra_args::known_flag(f);
        if !args.iter().any(|a| unknown(a.flag)) {
            continue;
        }
        let help = probed(cfg, &p.runtime).await.ok();
        let confirmed = |f: &str| !unknown(f) || help.as_ref().is_some_and(|c| c.is_live(f));
        let Some(list) = shown["profiles"][id]["extra_args"].as_array_mut() else {
            continue;
        };
        // `shown` keeps one token for each token of the list
        let mut at = 0;
        for a in args {
            if let Some(tokens) = list.get_mut(at..at + a.tokens.len())
                && !confirmed(a.flag)
                && a.value.is_some()
            {
                hidden = true;
                // only the value: the flag stays as `shown` gave it, which can be hidden
                if let [_, value] = tokens {
                    *value = json!(REDACTED);
                } else if let Some((flag, _)) = tokens[0].as_str().and_then(|t| t.split_once('=')) {
                    tokens[0] = json!(format!("{flag}={REDACTED}"));
                }
            }
            at += a.tokens.len();
        }
    }
    hidden
}

fn drop_nulls(v: Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, drop_nulls(v)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(drop_nulls).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// Verifies: REQ-CFG-013/AC1
    #[test]
    fn secrets_are_redacted_and_unset_keys_dropped() {
        let mut cfg = ConfigV2::default();
        cfg.legacy.control_token = Some("tok".into());
        cfg.legacy.infer_bearer = Some("key".into());
        cfg.upstream.port = 8081;
        let v = redacted(&cfg);
        assert_eq!(v["legacy"]["control_token"], REDACTED);
        assert_eq!(v["legacy"]["infer_bearer"], REDACTED);
        assert_eq!(v["upstream"]["port"], 8081);
        assert!(v["legacy"].get("host").is_none());
        assert!(!v.to_string().contains("tok\""));
        let v1 = ConfigV1 {
            control_token: Some("tok".into()),
            infer_bearer: Some("key".into()),
            port: Some(8081),
            ..ConfigV1::default()
        };
        let v = redacted_v1(&v1);
        assert_eq!(v["control_token"], REDACTED);
        assert_eq!(v["infer_bearer"], REDACTED);
        assert_eq!(v["port"], 8081);
        assert!(v.get("host").is_none());
    }

    /// Verifies: REQ-SEC-006/AC1, REQ-CFG-013/AC1
    ///
    /// The second line behind the refusal: no config that loads holds these.
    #[test]
    fn a_secret_of_an_env_table_is_redacted() {
        let text = "schema_version = 2\n[runtimes.r]\ntype = \"llama.cpp\"\nserver = \"/x\"\n\
             [profiles.p]\nruntime = \"r\"\nmodel = \"/m\"\n\
             [helpers.h]\nrole = \"embedding\"\nruntime = \"r\"\nmodel = \"/e\"\nport = 8090\n";
        let mut cfg = crate::config::parse_v2(text, Path::new("c.toml"), &|_| None).unwrap();
        let set = |m: &mut std::collections::BTreeMap<String, String>, k: &str, v: &str| {
            m.insert(k.into(), v.into());
        };
        for r in cfg.runtimes.values_mut() {
            set(&mut r.env, "HF_TOKEN", "s-env");
            set(&mut r.env, "https_proxy", "http://u:s-proxy@h");
            set(&mut r.env, "HF_TOKEN_PATH", "/kept");
        }
        for p in cfg.profiles.values_mut() {
            set(&mut p.process_env, "LLAMA_API_KEY", "s-process");
            p.extra_args = vec![
                "--ui-mcp-proxy-header".into(),
                "Authorization: Bearer s-header".into(),
            ];
        }
        for h in cfg.helpers.values_mut() {
            set(&mut h.process_env, "HF_TOKEN", "s-helper");
        }
        let shown = redacted(&cfg).to_string();
        for s in ["s-env", "s-proxy", "s-process", "s-header", "s-helper"] {
            assert!(!shown.contains(s), "{s}: {shown}");
        }
        assert!(shown.contains("/kept"), "{shown}");
        // the same values are taken out of the runtime's output
        let secrets = crate::runtime::extra_args::config_secrets(&cfg, None);
        for s in [
            "s-env",
            "http://u:s-proxy@h",
            "s-process",
            "Authorization: Bearer s-header",
            "s-helper",
        ] {
            assert!(secrets.iter().any(|x| x == s), "{s}: {secrets:?}");
        }
        assert!(!secrets.iter().any(|x| x == "/kept"), "{secrets:?}");
    }
}
