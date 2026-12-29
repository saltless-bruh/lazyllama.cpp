//! Secrets named by `*_env` or `*_file` (REQ-SEC-003/AC1, AC2): the control token and the
//! upstream router's key. Exactly one source may be set, together with the v1 literal.

use super::loader::{Env, validate_key_file};
use super::schema::ConfigV1;
use super::schema_v2::ConfigV2;
use super::validation::ConfigError;
use super::validation::shown_variable;
use std::path::Path;

/// The config keys of one secret, for its messages.
struct Keys {
    literal: &'static str,
    env: &'static str,
    file: &'static str,
    /// What the three sources are called together.
    sources: &'static str,
}

const CONTROL_TOKEN: Keys = Keys {
    literal: "control_token",
    env: "control_token_env",
    file: "control_token_file",
    sources: "control_token, control_token_env, control_token_file",
};

const UPSTREAM_KEY: Keys = Keys {
    literal: "infer_bearer",
    env: "upstream.api_key_env",
    file: "upstream.api_key_file",
    sources: "infer_bearer, upstream.api_key_env, upstream.api_key_file",
};

/// Where a secret may come from.
struct Sources<'a> {
    literal: Option<&'a str>,
    env_name: Option<&'a str>,
    file: Option<&'a str>,
}

/// Exactly one of `control_token` (deprecated v1 literal), `control_token_env`, `control_token_file`.
pub fn resolve_control_token(
    cfg: &ConfigV1,
    config_file: &Path,
    env: Env,
    notes: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let src = Sources {
        literal: cfg.control_token.as_deref(),
        env_name: cfg.control_token_env.as_deref(),
        file: cfg.control_token_file.as_deref(),
    };
    resolve_control(&src, config_file, env, notes)
}

/// The same for a loaded config: the v1 literal survives only in `legacy` (REQ-SEC-003/AC4).
pub fn resolve_control_token_v2(
    cfg: &ConfigV2,
    config_file: &Path,
    env: Env,
    notes: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let src = Sources {
        literal: cfg.legacy.control_token.as_deref(),
        env_name: cfg.security.control_token_env.as_deref(),
        file: cfg.security.control_token_file.as_deref(),
    };
    resolve_control(&src, config_file, env, notes)
}

fn resolve_control(
    src: &Sources,
    config_file: &Path,
    env: Env,
    notes: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let token = resolve(&CONTROL_TOKEN, src, config_file, env, notes)?;
    if token.is_some() && src.literal.is_some() {
        notes.push("control_token: a literal secret in config.toml is deprecated; use control_token_env or control_token_file (REQ-SEC-003)".to_string());
    }
    Ok(token)
}

/// The key of the router that another process runs (external mode): exactly one of the v1
/// `infer_bearer`, `upstream.api_key_env`, `upstream.api_key_file`. Managed mode never calls
/// this: the daemon makes its own key.
pub fn resolve_upstream_key(
    cfg: &ConfigV2,
    config_file: &Path,
    env: Env,
    notes: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let src = Sources {
        literal: cfg.legacy.infer_bearer.as_deref(),
        env_name: cfg.upstream.api_key_env.as_deref(),
        file: cfg.upstream.api_key_file.as_deref(),
    };
    resolve(&UPSTREAM_KEY, &src, config_file, env, notes)
}

fn resolve(
    keys: &Keys,
    src: &Sources,
    config_file: &Path,
    env: Env,
    notes: &mut Vec<String>,
) -> Result<Option<String>, ConfigError> {
    let err = |key: &str, expected: &str, found: String| ConfigError {
        file: config_file.to_path_buf(),
        line: None,
        col: None,
        key: key.into(),
        expected: expected.into(),
        found,
        hint: None,
    };
    let set = [
        src.literal.is_some(),
        src.env_name.is_some(),
        src.file.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if set > 1 {
        // the control token's key is its literal; the upstream key's first source that a v2
        // file can hold is the variable
        let at = if keys.literal == "control_token" {
            keys.literal
        } else {
            keys.env
        };
        return Err(err(
            at,
            &format!("exactly one of {}", keys.sources),
            format!("{set} set"),
        ));
    }
    if let Some(t) = src.literal {
        return Ok(Some(t.to_string()));
    }
    if let Some(name) = src.env_name {
        let v = super::legacy::env_value(name, env, notes).ok_or_else(|| {
            err(
                keys.env,
                "an environment variable with a value",
                format!("the variable {} is unset or empty", shown_variable(name)),
            )
        })?;
        return Ok(Some(v));
    }
    if let Some(path) = src.file {
        return read_secret(path)
            .map(Some)
            .map_err(|(expected, found)| err(keys.file, expected, found));
    }
    Ok(None)
}

/// A private file's content without the trailing newline; `(expected, found)` on refusal.
fn read_secret(path: &str) -> Result<String, (&'static str, String)> {
    let v = read_private(path).map_err(|e| match e {
        PrivateFile::Unreadable(e) => ("a readable file", e.to_string()),
        PrivateFile::NotPrivate(why) => ("a private key file", why),
    })?;
    let v = v.trim_end_matches(['\n', '\r']).to_string();
    if v.is_empty() {
        return Err(("a non-empty token", "empty file".to_string()));
    }
    Ok(v)
}

/// Why a secret file was not read.
pub(super) enum PrivateFile {
    Unreadable(std::io::Error),
    NotPrivate(String),
}

/// The text of a secret file. The path is opened once: the type, the mode and the owner that are
/// judged are those of the file that is read, whatever the path names afterwards.
pub(super) fn read_private(path: &str) -> Result<String, PrivateFile> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    // without O_NONBLOCK, the open of a FIFO waits for a writer before it can be refused
    let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOCTTY;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .map_err(PrivateFile::Unreadable)?;
    let meta = file.metadata().map_err(PrivateFile::Unreadable)?;
    let my_uid = rustix::process::geteuid().as_raw();
    validate_key_file(meta.is_file(), meta.mode(), meta.uid(), my_uid)
        .map_err(PrivateFile::NotPrivate)?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(PrivateFile::Unreadable)?;
    Ok(text)
}
