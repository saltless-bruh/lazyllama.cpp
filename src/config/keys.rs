//! Labeled keys (REQ-SEC-014): turn `[[security.keys]]` entries into secrets the daemon can
//! match a bearer against. A missing variable or a file that is not private is a config error.

use super::loader::{Env, validate_key_file};
use super::schema_v2::{ConfigV2, KeyScope};
use super::validation::ConfigError;
use std::path::Path;

/// One key with its secret read. The secret never appears in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedKey {
    pub label: String,
    pub scope: KeyScope,
    pub secret: String,
}

impl std::fmt::Debug for ResolvedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedKey")
            .field("label", &self.label)
            .field("scope", &self.scope)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Read every key's secret, from its environment variable or its private file.
pub fn resolve_keys(
    cfg: &ConfigV2,
    config_file: &Path,
    env: Env,
) -> Result<Vec<ResolvedKey>, ConfigError> {
    cfg.security
        .keys
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let at = |field: &str, expected: &str, found: String| {
                ConfigError::at(
                    config_file,
                    &format!("security.keys[{i}].{field}"),
                    expected,
                    found,
                )
            };
            let secret = match (&k.env, &k.file) {
                (Some(name), None) => env(name).filter(|v| !v.is_empty()).ok_or_else(|| {
                    at(
                        "env",
                        "an environment variable with a value",
                        format!("{name} is unset or empty"),
                    )
                })?,
                (None, Some(path)) => {
                    read_key_file(path).map_err(|m| at("file", "a private key file", m))?
                }
                _ => {
                    return Err(at(
                        "env",
                        "exactly one of env, file",
                        "none or both".to_string(),
                    ));
                }
            };
            Ok(ResolvedKey {
                label: k.label.clone(),
                scope: k.scope,
                secret,
            })
        })
        .collect()
}

fn read_key_file(path: &str) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    let my_uid = rustix::process::geteuid().as_raw();
    validate_key_file(meta.is_file(), meta.mode(), meta.uid(), my_uid)?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let secret = text.trim_end_matches(['\n', '\r']);
    if secret.is_empty() {
        return Err(format!("{path}: empty file"));
    }
    Ok(secret.to_string())
}
