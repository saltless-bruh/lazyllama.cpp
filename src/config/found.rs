//! What a diagnostic says of the value that it found (REQ-CFG-003/AC2), and where the key
//! stands. The value is named, except where it can be a secret (INV-16): by its place, or by
//! its own form. Then only the type is said.

use super::secret_literal::{credential_form, credential_name};
use super::validation::ConfigError;

/// Said instead of a value that can be a secret.
const HIDDEN: &str = "(value not shown)";

/// Tables whose values reach a runtime, or name keys and tokens.
const SECRET_TABLES: &[&str] = &[
    "extra_args",
    "env",
    "process_env",
    "preset_globals",
    "security",
];

/// The names of a dotted key path, without list indexes.
fn names(key: &str) -> impl DoubleEndedIterator<Item = &str> {
    key.split('.')
        .map(|n| n.split('[').next().unwrap_or_default())
}

/// Can the value at `key` be a secret because of where it stands?
fn secret_place(key: &str) -> bool {
    names(key).any(|n| SECRET_TABLES.contains(&n))
        || names(key).next_back().is_some_and(credential_name)
}

/// `said` of the value `raw` at `key`, or `kind` alone when the value can be a secret.
fn unless_secret(key: &str, raw: &str, kind: &str, said: String) -> String {
    if secret_place(key) || credential_form(raw) {
        format!("{kind} {HIDDEN}")
    } else {
        said
    }
}

/// A text value of the file.
pub(super) fn text(key: &str, value: &str) -> String {
    unless_secret(key, value, "string", format!("{value:?}"))
}

/// A value of any type. A list or a table is named by its type.
pub(super) fn value(key: &str, value: &toml::Value) -> String {
    let (kind, raw) = match value {
        toml::Value::String(s) => ("string", s.clone()),
        toml::Value::Integer(n) => ("integer", n.to_string()),
        toml::Value::Float(n) => ("float", n.to_string()),
        toml::Value::Boolean(b) => ("boolean", b.to_string()),
        toml::Value::Datetime(d) => ("date", d.to_string()),
        toml::Value::Array(_) => return "array".to_string(),
        toml::Value::Table(_) => return "table".to_string(),
    };
    let said = match value {
        toml::Value::String(s) => format!("string {s:?}"),
        _ => format!("{kind} `{raw}`"),
    };
    unless_secret(key, &raw, kind, said)
}

/// The type of a value alone: for a key that nobody knows, which can be a mistyped place of
/// secrets.
pub(super) fn hidden(value: &toml::Value) -> String {
    let kind = match value {
        toml::Value::String(_) => "string",
        toml::Value::Integer(_) => "integer",
        toml::Value::Float(_) => "float",
        toml::Value::Boolean(_) => "boolean",
        toml::Value::Datetime(_) => "date",
        toml::Value::Array(_) => "array",
        toml::Value::Table(_) => "table",
    };
    format!("{kind} {HIDDEN}")
}

/// serde's own words for what it found: `string "x"`, ``integer `5` ``, `sequence`, `map`.
pub(super) fn serde(key: &str, found: &str) -> String {
    let start = found.find(['"', '`']);
    let (kind, rest) = found.split_at(start.unwrap_or(found.len()));
    let kind = match kind.trim() {
        "floating point" => "float",
        "sequence" => "array",
        "map" => "table",
        other => other,
    };
    if start.is_none() {
        return kind.to_string();
    }
    let raw = rest
        .get(1..rest.len().saturating_sub(1))
        .unwrap_or_default();
    unless_secret(key, raw, kind, found.to_string())
}

/// `e` with the line and column of its key, when `text` of the file of `e` holds that key.
pub(super) fn locate(mut e: ConfigError, text: &str) -> ConfigError {
    if e.line.is_some() || e.key.is_empty() {
        return e;
    }
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return e;
    };
    if let Some(at) = position(doc.as_table(), &e.key) {
        let (line, col) = super::validation::line_col(text, at);
        (e.line, e.col) = (Some(line), Some(col));
    }
    e
}

/// Where the value at the dotted `key` starts. A name can hold dots, so each name of the table
/// is compared with the start of the path.
fn position(table: &dyn toml_edit::TableLike, key: &str) -> Option<usize> {
    table.iter().find_map(|(name, item)| {
        let rest = key.strip_prefix(name)?;
        if rest.is_empty() {
            return item.span().map(|s| s.start);
        }
        if let Some(rest) = rest.strip_prefix('.') {
            return position(item.as_table_like()?, rest);
        }
        // `name[2].field`
        let (index, rest) = rest.strip_prefix('[')?.split_once(']')?;
        let index: usize = index.parse().ok()?;
        let rest = rest.strip_prefix('.');
        if let Some(tables) = item.as_array_of_tables() {
            let table = tables.get(index)?;
            return match rest {
                Some(rest) => position(table, rest),
                None => table.span().map(|s| s.start),
            };
        }
        let value = item.as_array()?.get(index)?;
        match rest {
            Some(rest) => position(value.as_inline_table()?, rest),
            None => value.span().map(|s| s.start),
        }
    })
}
