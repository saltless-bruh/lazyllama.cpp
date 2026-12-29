//! Config validation and diagnostics: `ConfigError`, TOML error shaping, key suggestions.

use super::loader::{Env, expand_path};
use super::schema::{ConfigV1, SCHEMA_VERSION};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error(
    "{}{}: {}expected {}, found {}{}",
    .file.display(), line_col_suffix(.line, .col), key_prefix(.key), .expected, .found, hint_suffix(.hint)
)]
pub struct ConfigError {
    pub file: PathBuf,
    pub line: Option<usize>,
    pub col: Option<usize>,
    pub key: String,
    pub expected: String,
    pub found: String,
    pub hint: Option<String>,
}

impl ConfigError {
    /// A semantic error with no source span (the key is named instead).
    pub(crate) fn at(file: &Path, key: &str, expected: &str, found: impl Into<String>) -> Self {
        Self {
            file: file.to_path_buf(),
            line: None,
            col: None,
            key: key.into(),
            expected: expected.into(),
            found: found.into(),
            hint: None,
        }
    }
}

fn line_col_suffix(line: &Option<usize>, col: &Option<usize>) -> String {
    match (line, col) {
        (Some(l), Some(c)) => format!(":{l}:{c}"),
        _ => String::new(),
    }
}

fn key_prefix(key: &str) -> String {
    if key.is_empty() {
        String::new()
    } else {
        format!("{key}: ")
    }
}

fn hint_suffix(hint: &Option<String>) -> String {
    hint.as_ref()
        .map_or_else(String::new, |h| format!("\n  hint: {h}"))
}

pub(crate) fn validate(cfg: &mut ConfigV1, file: &Path, env: Env) -> Result<(), ConfigError> {
    let err = |key: &str, expected: &str, found: String| ConfigError {
        file: file.to_path_buf(),
        line: None,
        col: None,
        key: key.into(),
        expected: expected.into(),
        found,
        hint: None,
    };
    if let Some(v) = cfg.schema_version
        && v != SCHEMA_VERSION
    {
        return Err(err("schema_version", "1", v.to_string()));
    }
    if let Some(rb) = &cfg.router_base
        && !(rb.starts_with("http://") || rb.starts_with("https://"))
    {
        return Err(err(
            "router_base",
            "an http(s) URL",
            "another string".into(),
        ));
    }
    let base = file.parent().unwrap_or_else(|| Path::new("."));
    if let Some(p) = cfg.router_ini.take() {
        cfg.router_ini = Some(
            expand_path(&p, base, env).map_err(|e| err("router_ini", "an expandable path", e))?,
        );
    }
    if let Some(p) = cfg.llama_server.take() {
        cfg.llama_server = Some(
            expand_path(&p, base, env).map_err(|e| err("llama_server", "an expandable path", e))?,
        );
    }
    if cfg.runtime_process_mode == Some(super::schema::ProcessMode::Managed)
        && cfg.llama_server.is_none()
    {
        return Err(err(
            "runtime_process_mode",
            "\"external\", or set llama_server for managed mode",
            "\"managed\" without llama_server".to_string(),
        ));
    }
    if let Some(p) = &cfg.preload_profile
        && !cfg.profiles.contains_key(p)
    {
        return Err(err(
            "preload_profile",
            "the id of a profile in [profiles]",
            shown_id(p),
        ));
    }
    if let Some(p) = cfg.control_token_file.take() {
        cfg.control_token_file = Some(
            expand_path(&p, base, env)
                .map_err(|e| err("control_token_file", "an expandable path", e))?,
        );
    }
    Ok(())
}

// No diagnostic repeats a value of the file (REQ-CFG-006, INV-16): a value can be a secret, also
// where no key asks for one. Key names and table names are said.

/// What a diagnostic says of the value that stands where another type is due.
pub(super) fn found_type(value: &toml::Value) -> &'static str {
    match value {
        toml::Value::String(_) => "string",
        toml::Value::Integer(_) => "integer",
        toml::Value::Float(_) => "float",
        toml::Value::Boolean(_) => "boolean",
        toml::Value::Array(_) => "array",
        toml::Value::Table(_) => "table",
        toml::Value::Datetime(_) => "date",
    }
}

/// A reference to a table of the config, which the message needs: said when it has the form
/// of an ID.
pub(super) fn shown_id(id: &str) -> String {
    if super::id_ok(id) {
        format!("{id:?}")
    } else {
        "a string that is no ID (not shown)".to_string()
    }
}

/// The name of an environment variable, said when it has the form of one.
pub(super) fn shown_variable(name: &str) -> &str {
    let plain = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    if name.chars().all(plain) {
        name
    } else {
        "(name not shown)"
    }
}

/// serde's `found` text without the value: `string "x"` is `string`. A number with a short
/// unit (`"9gb"`, a size written wrong) can hold no secret and says what is wrong, so it stays.
fn without_value(found: &str) -> String {
    if let Some(text) = found
        .strip_prefix("string \"")
        .and_then(|t| t.strip_suffix('"'))
        && is_quantity(text)
    {
        return found.to_string();
    }
    let kind = found.split(['"', '`']).next().unwrap_or_default().trim();
    match kind {
        "string" => "string",
        "integer" => "integer",
        "floating point" => "float",
        "boolean" => "boolean",
        "sequence" => "array",
        "map" => "table",
        "character" => "character",
        "unit variant" | "newtype variant" => "a value of another form",
        _ => "another value",
    }
    .to_string()
}

fn is_quantity(text: &str) -> bool {
    let digits = text.len()
        - text
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
            .len();
    let unit = &text[digits..];
    (1..=8).contains(&digits)
        && text.starts_with(|c: char| c.is_ascii_digit())
        && unit.len() <= 3
        && unit.chars().all(|c| c.is_ascii_alphabetic())
}

pub(crate) fn toml_error(file: &Path, text: &str, key: &str, e: &toml::de::Error) -> ConfigError {
    let (line, col) = match e.span() {
        Some(s) => {
            let (l, c) = line_col(text, s.start);
            (Some(l), Some(c))
        }
        None => (None, None),
    };
    let (key, expected, found, hint) = humanize(key, e.message());
    ConfigError {
        file: file.to_path_buf(),
        line,
        col,
        key,
        expected,
        found,
        hint,
    }
}

fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

/// Turn serde's wording into the REQ-CFG-003/AC2 shape: (key, expected, found, hint).
fn humanize(key: &str, msg: &str) -> (String, String, String, Option<String>) {
    if let Some(rest) = msg.strip_prefix("unknown field `") {
        let (field, tail) = rest.split_once('`').unwrap_or((rest, ""));
        let known: Vec<String> = tail
            .split('`')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect();
        let hint = closest(field, &known).map(|k| format!("did you mean `{k}`?"));
        let expected = if known.is_empty() {
            "no keys here".to_string()
        } else {
            format!("one of {}", known.join(", "))
        };
        // toml reports the unknown key after entering it, so the path may already end in it.
        let already = key == field || key.ends_with(&format!(".{field}"));
        let full = if already {
            key.to_string()
        } else {
            join(key, field)
        };
        return (full, expected, format!("unknown key `{field}`"), hint);
    }
    if let Some(rest) = msg.strip_prefix("missing field `") {
        let field = rest.trim_end_matches('`');
        return (
            join(key, field),
            "a value".to_string(),
            "nothing".to_string(),
            None,
        );
    }
    if let Some(rest) = msg.strip_prefix("invalid type: ")
        && let Some((found, expected)) = rest.rsplit_once(", expected ")
    {
        return (
            key.to_string(),
            type_name(expected),
            without_value(found),
            None,
        );
    }
    if let Some(rest) = msg.strip_prefix("unknown variant `")
        && let Some((_, expected)) = rest.rsplit_once(", expected ")
    {
        let found = "an unknown value".to_string();
        return (key.to_string(), expected.to_string(), found, None);
    }
    if let Some(rest) = msg.strip_prefix("invalid value: ")
        && let Some((found, expected)) = rest.rsplit_once(", expected ")
    {
        return (
            key.to_string(),
            expected.to_string(),
            without_value(found),
            None,
        );
    }
    (
        key.to_string(),
        "valid TOML".to_string(),
        msg.to_string(),
        None,
    )
}

fn type_name(serde_expected: &str) -> String {
    match serde_expected {
        "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64" | "usize" | "isize" => {
            "integer".into()
        }
        "f32" | "f64" => "float".into(),
        "a string" | "string" => "string".into(),
        "a boolean" | "boolean" => "boolean".into(),
        "a map" | "a table" | "map" => "table".into(),
        other => other.trim_start_matches("a ").to_string(),
    }
}

fn join(path: &str, field: &str) -> String {
    if path.is_empty() {
        field.to_string()
    } else {
        format!("{path}.{field}")
    }
}

pub(crate) fn closest(field: &str, known: &[String]) -> Option<String> {
    known
        .iter()
        .map(|k| (edit_distance(field, k), k))
        .filter(|(d, _)| *d <= 3)
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k.clone())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::config::loader::parse;

    fn env<'a>(map: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            map.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Verifies: REQ-CFG-003/AC2
    #[test]
    fn type_error_reports_file_line_col_key_expected_found() {
        let text = "port = 8080\n[profiles.big-moe]\nmodel = \"m.gguf\"\nest_vram_gb = \"9gb\"\n";
        let e = parse(text, Path::new("config.toml"), &env(&[])).unwrap_err();
        let s = e.to_string();
        assert!(s.starts_with("config.toml:4:"), "line is required: {s}");
        assert!(
            s.ends_with(": profiles.big-moe.est_vram_gb: expected float, found string \"9gb\""),
            "{s}"
        );
        assert!(e.col.is_some(), "column is required (REQ-CFG-003/AC2)");
    }

    /// Verifies: REQ-CFG-004/AC1, REQ-CFG-004/AC2
    #[test]
    fn unknown_key_is_rejected_with_the_closest_known_key() {
        let text = "[profiles.a]\nmodel = \"m\"\nest_vram_bg = 1.0\n";
        let e = parse(text, Path::new("c.toml"), &env(&[])).unwrap_err();
        assert_eq!(e.key, "profiles.a.est_vram_bg");
        assert_eq!(e.found, "unknown key `est_vram_bg`");
        assert_eq!(e.hint.as_deref(), Some("did you mean `est_vram_gb`?"));
        assert!(e.line.is_some(), "unknown keys carry a span: {e}");
    }

    /// Verifies: REQ-CFG-005/AC2
    #[test]
    fn unsupported_schema_version_is_config_invalid() {
        let e = parse("schema_version = 2\n", Path::new("c.toml"), &env(&[])).unwrap_err();
        assert_eq!(
            (e.key.as_str(), e.expected.as_str(), e.found.as_str()),
            ("schema_version", "1", "2")
        );
    }

    /// Verifies: REQ-CFG-003/AC2
    #[test]
    fn missing_required_key_and_top_level_unknown_key_name_the_full_path() {
        let e = parse(
            "[profiles.a]\noffload = true\n",
            Path::new("c.toml"),
            &env(&[]),
        )
        .unwrap_err();
        assert_eq!(
            (e.key.as_str(), e.found.as_str()),
            ("profiles.a.model", "nothing")
        );
        let e = parse("control_prot = 1\n", Path::new("c.toml"), &env(&[])).unwrap_err();
        assert_eq!(e.key, "control_prot");
    }
}
