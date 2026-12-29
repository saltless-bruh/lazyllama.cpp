//! `config migrate`: the file side of the migration (REQ-CFG-010/AC3, REQ-CFG-012/AC1).
use super::found;
use super::loader::{Env, parse};
use super::migrate::{RouterIni, to_v2};
use super::schema::ConfigV1;
use super::schema_v2::LegacyV1;
use super::validation::{ConfigError, toml_error};
use super::validation_v2::validate_v2;
use crate::storage::config_files;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What `write` did.
#[derive(Debug, Clone, PartialEq)]
pub struct MigrateReport {
    /// The copy of the v1 config.
    pub backup: PathBuf,
    /// The copy of the router INI, beside the config backup (the INI itself is never touched).
    pub router_ini_backup: Option<PathBuf>,
    pub notes: Vec<String>,
}

fn io_error(path: &Path, key: &str, what: &str, e: &std::io::Error) -> ConfigError {
    ConfigError::at(path, key, what, e.to_string())
}

/// A literal secret is never written into the new file (REQ-SEC-003).
fn refuse_literals(v1: &ConfigV1, path: &Path) -> Result<(), ConfigError> {
    for (set, key, hint) in [
        (
            v1.infer_bearer.is_some(),
            "infer_bearer",
            "remove `infer_bearer` and run `config migrate` again. Then, for a router that another process runs, set `upstream.api_key_env` (a variable that holds the key) or `upstream.api_key_file` under `[upstream]` in the new file, and restart the daemon",
        ),
        (
            v1.control_token.is_some(),
            "control_token",
            "set `control_token_env` or `control_token_file`, remove `control_token`, then run `config migrate` again",
        ),
    ] {
        if set {
            let mut e = ConfigError::at(
                path,
                key,
                "no literal secret: v2 never stores one",
                "a literal value (not shown)",
            );
            e.hint = Some(hint.into());
            return Err(e);
        }
    }
    Ok(())
}

fn read_ini(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path)
        .map_err(|e| io_error(path, "router_ini", "a readable router INI", &e))
}

/// Migrate the v1 config at `path` in place. The router INI is `router_ini` or the file the
/// config names; it is read, never changed. Nothing is written until the result validates.
pub fn write(
    path: &Path,
    router_ini: Option<&Path>,
    env: Env,
) -> Result<MigrateReport, ConfigError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| io_error(path, "", "a readable config file", &e))?;
    let doc: toml::Table = toml::from_str(&text).map_err(|e| toml_error(path, &text, "", &e))?;
    if let Some(v) = doc.get("schema_version").and_then(toml::Value::as_integer)
        && v != 1
    {
        return Err(ConfigError::at(
            path,
            "schema_version",
            "absent or 1: a v1 file to migrate",
            format!("{v} (nothing to migrate)"),
        ));
    }
    let v1 = parse(&text, path, env)?;
    refuse_literals(&v1, path)?;
    let ini_path = router_ini
        .map(Path::to_path_buf)
        .or_else(|| v1.router_ini.as_deref().map(PathBuf::from));
    let ini_text = ini_path.as_deref().map(read_ini).transpose()?;
    let ri = ini_path
        .as_deref()
        .zip(ini_text.as_deref())
        .map(|(path, text)| RouterIni { text, path });
    let (mut cfg, notes) = to_v2(&v1, path, ri).map_err(|e| found::locate(e, &text))?;
    if cfg.runtimes.is_empty() && !cfg.profiles.is_empty() {
        let mut e = ConfigError::at(
            path,
            "llama_server",
            "the llama-server path: every v2 profile belongs to a runtime",
            "not set",
        );
        e.hint = Some(
            "add one of these to the v1 file, then run `config migrate` again. `llama_server` \
             with `runtime_process_mode = \"external\"` stays in external mode. `llama_server` \
             alone changes to managed mode: the daemon starts its own llama-server"
                .into(),
        );
        return Err(e);
    }
    cfg.legacy = LegacyV1::default();
    validate_v2(&cfg, path)?;
    let body = toml::to_string_pretty(&cfg)
        .map_err(|e| ConfigError::at(path, "", "a config that serializes", e.to_string()))?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let out = format!(
        "# Migrated from schema v1 by `lazyllama config migrate`; the v1 file is kept as {name}.v1.bak*.\n{body}"
    );
    let ids: BTreeSet<&String> = cfg.profiles.keys().collect();
    let back = super::loader::parse_v2(&out, path, env)?;
    if back.profiles.keys().collect::<BTreeSet<_>>() != ids {
        return Err(ConfigError::at(
            path,
            "profiles",
            "the migrated file to read back with the same profiles",
            "a different set",
        ));
    }
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let backup = config_files::backup_numbered(path, dir, &format!("{name}.v1.bak"))
        .map_err(|e| io_error(path, "", "a backup of the v1 file", &e))?;
    let router_ini_backup = match &ini_path {
        Some(p) => {
            let stem = format!(
                "{}.router.ini",
                backup
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            );
            Some(
                config_files::backup_numbered(p, dir, &stem)
                    .map_err(|e| io_error(p, "router_ini", "a backup of the router INI", &e))?,
            )
        }
        None => None,
    };
    config_files::write_atomic(path, &out)
        .map_err(|e| io_error(path, "", "a writable config file", &e))?;
    Ok(MigrateReport {
        backup,
        router_ini_backup,
        notes,
    })
}
