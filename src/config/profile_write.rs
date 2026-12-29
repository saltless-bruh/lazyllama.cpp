//! `profile derive-baseline`: the file side (REQ-PROF-006/AC1). A new `[profiles.<id>]` table is
//! added at the end of the config file, after a backup, and only when the whole new text reads
//! back as a valid v2 config. The old text is kept byte for byte.
use super::loader::{Env, parse_v2};
use super::schema_v2_defs::Profile;
use super::validation::ConfigError;
use super::validation_v2::id_ok;
use crate::storage::config_files;
use std::path::{Path, PathBuf};

/// What `add_profile` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedProfile {
    /// The copy of the config as it was.
    pub backup: PathBuf,
}

fn refuse(path: &Path, key: &str, expected: &str, found: String) -> ConfigError {
    ConfigError::at(path, key, expected, found)
}

/// Append profile `id` to the config file at `path`. `existing` are the IDs the daemon runs
/// with (the file's own and any `profiles/*.toml`): the new ID must differ from each ignoring
/// case (CR-14). A literal secret in `process_env`, by the rule of the loader, is refused: the file never
/// holds one.
pub fn add_profile(
    path: &Path,
    id: &str,
    profile: &Profile,
    existing: &[String],
    env: Env,
) -> Result<AddedProfile, ConfigError> {
    let key = format!("profiles.{id}");
    if !id_ok(id) {
        return Err(refuse(
            path,
            &key,
            "an ID of 1 to 64 letters, digits, `.`, `_` or `-`, starting with a letter or digit",
            format!("{id:?}"),
        ));
    }
    if let Some(other) = existing.iter().find(|e| e.eq_ignore_ascii_case(id)) {
        return Err(refuse(
            path,
            &key,
            "a profile ID not in use (IDs are unique ignoring case)",
            format!("{id:?} (the profile {other:?} exists)"),
        ));
    }
    let literal = |(k, v): &(&String, &String)| super::literal_secret(k, v);
    if let Some((name, _)) = profile.process_env.iter().find(literal) {
        return Err(refuse(
            path,
            &format!("{key}.process_env.{name}"),
            "no literal secret: the config never stores one",
            "a literal secret (value not shown)".to_string(),
        ));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| refuse(path, "", "a readable config file", e.to_string()))?;
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        refuse(path, "", "a TOML config file", e.message().to_string())
    })?;
    if doc.get("schema_version").and_then(toml::Value::as_integer) != Some(2) {
        return Err(refuse(
            path,
            "schema_version",
            "2: run `lazyllama config migrate` first",
            "a v1 file".to_string(),
        ));
    }
    let table = toml::Table::from_iter([(
        "profiles".to_string(),
        toml::Value::Table(toml::Table::from_iter([(
            id.to_string(),
            toml::Value::try_from(profile)
                .map_err(|e| refuse(path, &key, "a profile that serializes", e.to_string()))?,
        )])),
    )]);
    let body = toml::to_string(&table)
        .map_err(|e| refuse(path, &key, "a profile that serializes", e.to_string()))?;
    let gap = if text.ends_with('\n') { "\n" } else { "\n\n" };
    let new_text = format!("{text}{gap}{body}");
    let back = parse_v2(&new_text, path, env)?;
    if back.profiles.get(id) != Some(profile) {
        return Err(refuse(
            path,
            &key,
            "the new profile to read back as written",
            "a different profile".to_string(),
        ));
    }
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let backup = config_files::backup_numbered(path, dir, &format!("{name}.derive.bak"))
        .map_err(|e| refuse(path, "", "a backup of the config", e.to_string()))?;
    config_files::write_atomic(path, &new_text)
        .map_err(|e| refuse(path, "", "a writable config file", e.to_string()))?;
    Ok(AddedProfile { backup })
}
