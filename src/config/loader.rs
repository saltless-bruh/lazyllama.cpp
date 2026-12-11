//! Config loading: path resolution, TOML parsing entry points, path expansion, secrets.

use super::schema::{ConfigV1, Loaded, Source};
use super::validation::{ConfigError, toml_error, validate};
use std::path::{Path, PathBuf};

/// Environment lookup, injected so tests never touch the process environment.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// `--config` wins; else `$XDG_CONFIG_HOME/lazyllama/config.toml`; else `~/.config/…`.
/// `SUDO_USER` is deliberately ignored (REQ-CFG-001/AC3).
pub fn resolve_path(flag: Option<&Path>, env: Env) -> (PathBuf, Source) {
    if let Some(p) = flag {
        return (p.to_path_buf(), Source::Flag);
    }
    if let Some(x) = env("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        return (PathBuf::from(x).join("lazyllama/config.toml"), Source::Xdg);
    }
    let home = env("HOME").unwrap_or_default();
    (
        PathBuf::from(home).join(".config/lazyllama/config.toml"),
        Source::Home,
    )
}

pub fn load(flag: Option<&Path>, env: Env) -> Result<Loaded, ConfigError> {
    let (path, source) = resolve_path(flag, env);
    let mut notes = Vec::new();
    let path = match source {
        Source::Flag => path,
        _ => super::legacy::readable(path, "config", &mut notes),
    };
    notes.insert(
        0,
        format!("config: {} ({})", path.display(), source.label()),
    );
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && source != Source::Flag => {
            notes.push("config: no file found; starting with documented defaults".to_string());
            return Ok(Loaded {
                config: ConfigV1::default(),
                path,
                source: Source::Defaults,
                notes,
            });
        }
        Err(e) => {
            return Err(ConfigError {
                file: path,
                line: None,
                col: None,
                key: String::new(),
                expected: "a readable config file".into(),
                found: e.to_string(),
                hint: None,
            });
        }
    };
    let config = parse(&text, &path, env)?;
    if config.schema_version.is_none() {
        notes.push("config: schema_version absent; treated as v1".to_string());
    }
    Ok(Loaded {
        config,
        path,
        source,
        notes,
    })
}

pub fn parse(text: &str, file: &Path, env: Env) -> Result<ConfigV1, ConfigError> {
    let de = toml::de::Deserializer::parse(text).map_err(|e| toml_error(file, text, "", &e))?;
    let mut cfg: ConfigV1 = serde_path_to_error::deserialize(de).map_err(|e| {
        let key = match e.path().to_string() {
            p if p == "." => String::new(),
            p => p,
        };
        toml_error(file, text, &key, e.inner())
    })?;
    validate(&mut cfg, file, env)?;
    Ok(cfg)
}

/// Expand `~`, `$VAR`, `${VAR}`; resolve a relative result against `base` (REQ-CFG-007).
pub fn expand_path(raw: &str, base: &Path, env: Env) -> Result<String, String> {
    let mut s = raw.to_string();
    if s == "~" || s.starts_with("~/") {
        let home = env("HOME").ok_or_else(|| "undefined variable HOME".to_string())?;
        s.replace_range(0..1, &home);
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(off) = s[i..].find('$') {
        out.push_str(&s[i..i + off]);
        let after = &s[i + off + 1..];
        let (name, consumed) = if let Some(inner) = after.strip_prefix('{') {
            let close = inner
                .find('}')
                .ok_or_else(|| "unterminated `${`".to_string())?;
            (&inner[..close], close + 2)
        } else {
            let n = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            (&after[..n], n)
        };
        if name.is_empty() {
            return Err("`$` must be followed by a variable name".to_string());
        }
        out.push_str(&env(name).ok_or_else(|| format!("undefined variable {name}"))?);
        i += off + 1 + consumed;
    }
    out.push_str(&s[i..]);
    let p = Path::new(&out);
    Ok(if p.is_absolute() {
        out
    } else {
        base.join(p).to_string_lossy().into_owned()
    })
}

/// Pure check behind REQ-SEC-003/AC2: regular file, no group/other bits, owned by us.
pub fn validate_key_file(
    is_file: bool,
    mode: u32,
    owner_uid: u32,
    my_uid: u32,
) -> Result<(), String> {
    if !is_file {
        return Err("not a regular file".to_string());
    }
    if mode & 0o077 != 0 {
        return Err(format!(
            "mode {:04o} is readable by group or others; chmod 600",
            mode & 0o7777
        ));
    }
    if owner_uid != my_uid {
        return Err(format!(
            "owned by uid {owner_uid}, not the daemon user {my_uid}"
        ));
    }
    Ok(())
}

/// Exactly one of `control_token` (deprecated literal), `control_token_env`, `control_token_file`.
pub fn resolve_control_token(
    cfg: &ConfigV1,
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
        cfg.control_token.is_some(),
        cfg.control_token_env.is_some(),
        cfg.control_token_file.is_some(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if set > 1 {
        return Err(err(
            "control_token",
            "exactly one of control_token, control_token_env, control_token_file",
            format!("{set} set"),
        ));
    }
    if let Some(t) = &cfg.control_token {
        notes.push("control_token: a literal secret in config.toml is deprecated; use control_token_env or control_token_file (REQ-SEC-003)".to_string());
        return Ok(Some(t.clone()));
    }
    if let Some(name) = &cfg.control_token_env {
        let v = super::legacy::env_value(name, env, notes).ok_or_else(|| {
            err(
                "control_token_env",
                "an environment variable with a value",
                format!("{name} is unset or empty"),
            )
        })?;
        return Ok(Some(v));
    }
    if let Some(path) = &cfg.control_token_file {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)
            .map_err(|e| err("control_token_file", "a readable file", e.to_string()))?;
        let my_uid = rustix::process::geteuid().as_raw();
        validate_key_file(meta.is_file(), meta.mode(), meta.uid(), my_uid)
            .map_err(|m| err("control_token_file", "a private key file", m))?;
        let v = std::fs::read_to_string(path)
            .map_err(|e| err("control_token_file", "a readable file", e.to_string()))?;
        let v = v.trim_end_matches(['\n', '\r']).to_string();
        if v.is_empty() {
            return Err(err(
                "control_token_file",
                "a non-empty token",
                "empty file".to_string(),
            ));
        }
        return Ok(Some(v));
    }
    Ok(None)
}

/// The bearer the TUI sends on its own HTTP calls, from the env var named by `client_key_env`
/// (REQ-SEC-013). Never a literal, never logged. (Moved here from `main.rs`, T1.6.)
pub fn client_bearer(env_name: Option<&str>, env: Env, notes: &mut Vec<String>) -> Option<String> {
    super::legacy::env_value(env_name?, env, notes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn env<'a>(map: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            map.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Verifies: REQ-CFG-007/AC1
    #[test]
    fn paths_expand_tilde_vars_braces_and_resolve_relative_to_the_config_dir() {
        let e = env(&[("HOME", "/h"), ("X", "ex")]);
        assert_eq!(expand_path("~/a", Path::new("/cfg"), &e).unwrap(), "/h/a");
        assert_eq!(
            expand_path("$X/b", Path::new("/cfg"), &e).unwrap(),
            "/cfg/ex/b"
        );
        assert_eq!(
            expand_path("/p/${X}_q", Path::new("/cfg"), &e).unwrap(),
            "/p/ex_q"
        );
        assert_eq!(
            expand_path("rel/r.ini", Path::new("/cfg"), &e).unwrap(),
            "/cfg/rel/r.ini"
        );
    }

    /// Verifies: REQ-CFG-007/AC2
    #[test]
    fn undefined_variable_in_a_path_is_config_invalid() {
        let text = "router_ini = \"$NOPE/router.ini\"\n";
        let e = parse(text, Path::new("c.toml"), &env(&[])).unwrap_err();
        assert_eq!(e.key, "router_ini");
        assert_eq!(e.found, "undefined variable NOPE");
    }

    /// Verifies: REQ-CFG-001/AC1, REQ-CFG-001/AC3
    #[test]
    fn resolution_prefers_flag_then_xdg_then_home_and_ignores_sudo_user() {
        let e = env(&[
            ("HOME", "/me"),
            ("XDG_CONFIG_HOME", "/xdg"),
            ("SUDO_USER", "root"),
        ]);
        assert_eq!(
            resolve_path(Some(Path::new("/f.toml")), &e),
            (PathBuf::from("/f.toml"), Source::Flag)
        );
        assert_eq!(
            resolve_path(None, &e),
            (PathBuf::from("/xdg/lazyllama/config.toml"), Source::Xdg)
        );
        let e2 = env(&[("HOME", "/me"), ("SUDO_USER", "root")]);
        assert_eq!(
            resolve_path(None, &e2),
            (
                PathBuf::from("/me/.config/lazyllama/config.toml"),
                Source::Home
            )
        );
    }

    /// Verifies: REQ-CFG-002/AC1, REQ-CFG-001/AC2
    #[test]
    fn missing_default_file_starts_with_defaults_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_string_lossy().into_owned();
        let l = load(None, &env(&[("HOME", &home)])).unwrap();
        assert_eq!(l.source, Source::Defaults);
        assert_eq!(l.config, ConfigV1::default());
        assert!(
            l.notes[0].contains(&home),
            "resolved path is logged: {:?}",
            l.notes
        );
        assert!(l.notes.iter().any(|n| n.contains("documented defaults")));
    }

    /// Verifies: REQ-CFG-002/AC2
    #[test]
    fn flag_pointing_at_a_missing_file_is_an_error() {
        let e = load(Some(Path::new("/nonexistent/x.toml")), &env(&[])).unwrap_err();
        assert_eq!(e.file, PathBuf::from("/nonexistent/x.toml"));
        assert_eq!(e.expected, "a readable config file");
    }

    /// Verifies: REQ-MIG-008/AC1
    #[test]
    fn old_config_location_loads_read_only_when_the_new_one_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_string_lossy().into_owned();
        let old = dir.path().join(".config/saltnitor/config.toml"); // invariants: allow old-name — REQ-MIG-008 fallback test
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "port = 8181\n").unwrap();
        let before = std::fs::read(&old).unwrap();
        let l = load(None, &env(&[("HOME", &home)])).unwrap();
        assert_eq!(l.path, old);
        assert_eq!(l.config.port, Some(8181));
        assert!(
            l.notes
                .iter()
                .any(|n| n.contains("REQ-MIG-008") && n.contains("lazyllama"))
        );
        assert_eq!(std::fs::read(&old).unwrap(), before);
        assert!(!dir.path().join(".config/lazyllama").exists());
        let new = dir.path().join(".config/lazyllama/config.toml");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&new, "port = 8282\n").unwrap();
        let l = load(None, &env(&[("HOME", &home)])).unwrap();
        assert_eq!((l.path, l.config.port), (new, Some(8282)));
    }

    /// Verifies: REQ-SEC-013/AC1
    #[test]
    fn client_bearer_comes_only_from_the_named_env_var() {
        let e = env(&[("LAZYLLAMA_T16_KEY", "k-from-env")]);
        let mut notes = Vec::new();
        assert_eq!(
            client_bearer(Some("LAZYLLAMA_T16_KEY"), &e, &mut notes).as_deref(),
            Some("k-from-env")
        );
        assert_eq!(
            client_bearer(Some("LAZYLLAMA_T16_MISSING"), &e, &mut notes),
            None
        );
        assert_eq!(client_bearer(None, &e, &mut notes), None);
        assert!(notes.is_empty());
    }
}
