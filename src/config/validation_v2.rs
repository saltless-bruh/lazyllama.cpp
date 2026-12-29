//! Semantic validation of a v2 config (REQ-CFG-006/AC1) and path expansion (REQ-CFG-007).
//! Environment state (missing binaries and models) is not checked here: see `availability`.

use super::found;
use super::loader::{Env, expand_path};
use super::schema::SCHEMA_VERSION_V2;
use super::schema_v2::ConfigV2;
use super::schema_v2_defs::RUNTIME_TYPE_LLAMA_CPP;
use super::validation::ConfigError;
use crate::model::params;
use crate::runtime::capability::KNOWN_CAPABILITIES;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One profile or helper ID and where it was written, for the uniqueness check.
pub(crate) struct IdEntry {
    pub section: &'static str,
    pub id: String,
    pub location: String,
}

const ID_PATTERN: &str = "^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$";

pub(crate) fn id_ok(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// IDs match the pattern and are unique ignoring ASCII case; both locations are named
/// (REQ-CFG-009/AC2, REQ-CFG-014/AC2).
pub(crate) fn check_ids(file: &Path, entries: &[IdEntry]) -> Result<(), ConfigError> {
    let mut seen: BTreeMap<String, &IdEntry> = BTreeMap::new();
    for e in entries {
        if !id_ok(&e.id) {
            return Err(ConfigError::at(
                file,
                &format!("{}.{}", e.section, e.id),
                &format!("an ID matching {ID_PATTERN}"),
                format!("{:?} ({})", e.id, e.location),
            ));
        }
        if let Some(first) = seen.insert(e.id.to_ascii_lowercase(), e) {
            return Err(ConfigError::at(
                file,
                &format!("{}.{}", e.section, e.id),
                "profile and helper IDs unique ignoring ASCII case",
                format!(
                    "`{}` ({}) and `{}` ({})",
                    first.id, first.location, e.id, e.location
                ),
            ));
        }
    }
    Ok(())
}

fn expand(raw: &str, key: &str, file: &Path, env: Env) -> Result<String, ConfigError> {
    let base = file.parent().unwrap_or_else(|| Path::new("."));
    expand_path(raw, base, env).map_err(|e| ConfigError::at(file, key, "an expandable path", e))
}

fn expand_buf(p: &mut PathBuf, key: &str, file: &Path, env: Env) -> Result<(), ConfigError> {
    *p = PathBuf::from(expand(&p.to_string_lossy(), key, file, env)?);
    Ok(())
}

fn expand_opt(
    p: &mut Option<PathBuf>,
    key: &str,
    file: &Path,
    env: Env,
) -> Result<(), ConfigError> {
    p.as_mut().map_or(Ok(()), |p| expand_buf(p, key, file, env))
}

fn expand_str(p: &mut Option<String>, key: &str, file: &Path, env: Env) -> Result<(), ConfigError> {
    if let Some(s) = p {
        *s = expand(s, key, file, env)?;
    }
    Ok(())
}

/// Expand `~`, `$VAR`, `${VAR}` in every path-valued key; relative paths resolve against the
/// config file's directory (REQ-CFG-007).
pub(crate) fn expand_paths(cfg: &mut ConfigV2, file: &Path, env: Env) -> Result<(), ConfigError> {
    expand_str(
        &mut cfg.security.control_token_file,
        "security.control_token_file",
        file,
        env,
    )?;
    for (i, k) in cfg.security.keys.iter_mut().enumerate() {
        expand_str(&mut k.file, &format!("security.keys[{i}].file"), file, env)?;
    }
    expand_str(
        &mut cfg.upstream.api_key_file,
        "upstream.api_key_file",
        file,
        env,
    )?;
    expand_opt(&mut cfg.storage.data_dir, "storage.data_dir", file, env)?;
    for (id, r) in &mut cfg.runtimes {
        let k = |f: &str| format!("runtimes.{id}.{f}");
        expand_buf(&mut r.server, &k("server"), file, env)?;
        expand_opt(&mut r.bench, &k("bench"), file, env)?;
        expand_opt(&mut r.moe_trace, &k("moe_trace"), file, env)?;
        expand_opt(&mut r.root, &k("root"), file, env)?;
        if let Some(p) = &mut r.previous {
            expand_buf(&mut p.server, &k("previous.server"), file, env)?;
            expand_opt(&mut p.bench, &k("previous.bench"), file, env)?;
            expand_opt(&mut p.moe_trace, &k("previous.moe_trace"), file, env)?;
            expand_opt(&mut p.root, &k("previous.root"), file, env)?;
        }
    }
    for (id, p) in &mut cfg.profiles {
        expand_buf(&mut p.model, &format!("profiles.{id}.model"), file, env)?;
    }
    for (id, h) in &mut cfg.helpers {
        expand_buf(&mut h.model, &format!("helpers.{id}.model"), file, env)?;
    }
    Ok(())
}

fn require(
    file: &Path,
    ok: bool,
    key: &str,
    expected: &str,
    found: String,
) -> Result<(), ConfigError> {
    if ok {
        Ok(())
    } else {
        Err(ConfigError::at(file, key, expected, found))
    }
}

fn validate_daemon(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    let d = &cfg.daemon;
    let exists = |id: &Option<String>, set: &dyn Fn(&str) -> bool, key: &str, what: &str| match id {
        Some(v) if !set(v) => Err(ConfigError::at(file, key, what, found::text(key, v))),
        _ => Ok(()),
    };
    require(
        file,
        d.port != 0,
        "daemon.port",
        "a port from 1 to 65535",
        d.port.to_string(),
    )?;
    require(
        file,
        cfg.upstream.port != 0,
        "upstream.port",
        "a port from 1 to 65535",
        cfg.upstream.port.to_string(),
    )?;
    require(
        file,
        d.port != cfg.upstream.port,
        "daemon.port",
        "a port different from upstream.port",
        d.port.to_string(),
    )?;
    exists(
        &d.default_runtime,
        &|v| cfg.runtimes.contains_key(v),
        "daemon.default_runtime",
        "the id of a runtime in [runtimes]",
    )?;
    exists(
        &d.fallback_profile,
        &|v| cfg.profiles.contains_key(v),
        "daemon.fallback_profile",
        "the id of a profile in [profiles]",
    )?;
    exists(
        &d.preload_profile,
        &|v| cfg.profiles.contains_key(v),
        "daemon.preload_profile",
        "the id of a profile in [profiles]",
    )?;
    if d.runtime_process_mode == Some(super::schema::ProcessMode::Managed)
        && cfg.default_runtime().is_none()
    {
        return Err(ConfigError::at(
            file,
            "daemon.runtime_process_mode",
            "\"external\", or a default runtime for managed mode",
            "\"managed\" without daemon.default_runtime",
        ));
    }
    Ok(())
}

fn validate_security(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    let mut labels = std::collections::BTreeSet::new();
    for (i, k) in cfg.security.keys.iter().enumerate() {
        let key = format!("security.keys[{i}]");
        require(
            file,
            !k.label.is_empty(),
            &format!("{key}.label"),
            "a non-empty label",
            "\"\"".into(),
        )?;
        require(
            file,
            labels.insert(k.label.as_str()),
            &format!("{key}.label"),
            "a unique label",
            found::text(&format!("{key}.label"), &k.label),
        )?;
        require(
            file,
            k.env.is_some() != k.file.is_some(),
            &key,
            "exactly one of env, file",
            format!(
                "{} set",
                usize::from(k.env.is_some()) + usize::from(k.file.is_some())
            ),
        )?;
    }
    // `require_auth = false` is only unsafe with a non-loopback listener. Every listener is
    // loopback or a UDS until `[remote]` gets keys (T9.1), so no check applies yet.
    Ok(())
}

fn validate_tables(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    let tables = [
        ("remote", &cfg.remote, "P9"),
        ("scheduler", &cfg.scheduler, "P6"),
        ("telemetry", &cfg.telemetry, "P5"),
    ];
    for (name, t, phase) in tables {
        if let Some(k) = t.keys().next() {
            return Err(ConfigError::at(
                file,
                &format!("{name}.{k}"),
                &format!("no keys in [{name}] yet (defined in {phase})"),
                format!("unknown key `{k}`"),
            ));
        }
    }
    for (key, v) in [
        ("oracle.reserve_vram_gb", cfg.oracle.reserve_vram_gb),
        ("oracle.reserve_ram_gb", cfg.oracle.reserve_ram_gb),
    ] {
        if let Some(v) = v {
            require(
                file,
                v.is_finite() && v >= 0.0,
                key,
                "a number of 0 or more",
                v.to_string(),
            )?;
        }
    }
    Ok(())
}

fn validate_runtimes_and_profiles(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    for (id, r) in &cfg.runtimes {
        require(
            file,
            r.kind == RUNTIME_TYPE_LLAMA_CPP,
            &format!("runtimes.{id}.type"),
            "\"llama.cpp\"",
            found::text(&format!("runtimes.{id}.type"), &r.kind),
        )?;
        if let Some(bad) = r
            .capability_overrides
            .keys()
            .find(|k| !KNOWN_CAPABILITIES.contains(&k.as_str()))
        {
            return Err(ConfigError::at(
                file,
                &format!("runtimes.{id}.capability_overrides.{bad}"),
                &format!("a capability name: {}", KNOWN_CAPABILITIES.join(", ")),
                format!("{bad:?}"),
            ));
        }
    }
    for (id, p) in &cfg.profiles {
        require(
            file,
            cfg.runtimes.contains_key(&p.runtime),
            &format!("profiles.{id}.runtime"),
            "the id of a runtime in [runtimes]",
            found::text(&format!("profiles.{id}.runtime"), &p.runtime),
        )?;
        if let Err((flag, param)) = params::check_extra_args(&p.extra_args) {
            return Err(ConfigError::at(
                file,
                &format!("profiles.{id}.extra_args"),
                &format!("no registry flag; set the typed param `{param}` instead of `{flag}`"),
                flag,
            ));
        }
        for (name, value) in &p.params {
            if let Err(expected) = params::check(name, value) {
                return Err(ConfigError::at(
                    file,
                    &format!("profiles.{id}.{name}"),
                    &expected,
                    found::value(&format!("profiles.{id}.{name}"), value),
                ));
            }
        }
    }
    Ok(())
}

fn validate_helpers(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    let mut ports: BTreeMap<u16, &str> = BTreeMap::new();
    for (id, h) in &cfg.helpers {
        let key = format!("helpers.{id}");
        require(
            file,
            cfg.runtimes.contains_key(&h.runtime),
            &format!("{key}.runtime"),
            "the id of a runtime in [runtimes]",
            found::text(&format!("{key}.runtime"), &h.runtime),
        )?;
        require(
            file,
            h.port != 0,
            &format!("{key}.port"),
            "a port from 1 to 65535",
            "0".into(),
        )?;
        for (port, owner) in [
            (cfg.upstream.port, "upstream.port"),
            (cfg.daemon.port, "daemon.port"),
        ] {
            require(
                file,
                h.port != port,
                &format!("{key}.port"),
                &format!("a port different from {owner}"),
                h.port.to_string(),
            )?;
        }
        if let Some(other) = ports.insert(h.port, id) {
            return Err(ConfigError::at(
                file,
                &format!("{key}.port"),
                &format!("a port different from helpers.{other}.port"),
                h.port.to_string(),
            ));
        }
    }
    Ok(())
}

/// Every check that needs no file system: ports, references, enums, IDs, empty tables.
pub fn validate_v2(cfg: &ConfigV2, file: &Path) -> Result<(), ConfigError> {
    require(
        file,
        cfg.schema_version == SCHEMA_VERSION_V2,
        "schema_version",
        "2",
        cfg.schema_version.to_string(),
    )?;
    let name = file
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut entries: Vec<IdEntry> = Vec::new();
    for (section, ids) in [
        ("profiles", cfg.profiles.keys().collect::<Vec<_>>()),
        ("helpers", cfg.helpers.keys().collect()),
    ] {
        entries.extend(ids.into_iter().map(|id| IdEntry {
            section,
            id: id.clone(),
            location: format!("{name} [{section}.{id}]"),
        }));
    }
    check_ids(file, &entries)?;
    validate_daemon(cfg, file)?;
    validate_security(cfg, file)?;
    validate_tables(cfg, file)?;
    validate_runtimes_and_profiles(cfg, file)?;
    validate_helpers(cfg, file)?;
    super::secret_literal::check(cfg, file)
}
