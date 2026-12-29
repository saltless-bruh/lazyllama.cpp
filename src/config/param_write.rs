//! The tuner's edit of one profile (REQ-CFG-012, REQ-TUI-004/AC3): the values of its params are
//! replaced, added or removed in the file that defines the profile. The edit splices the text at
//! the positions the parser reports, so every other byte stays; the result is read back and
//! compared before it is written, and a layout that cannot be edited that way is refused.

use super::loader::{Env, load_v2};
use super::promote_write::{self, PromoteWriteError, Reading};
use super::schema_v2_defs::Profile;
use super::toml_comments;
use super::validation::ConfigError;
use super::validation_v2::{expand_paths, validate_v2};
use crate::storage::config_files;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use toml_edit::{Document, Item, TableLike};

/// The wanted params by name; `None` removes the param.
pub type Changes = BTreeMap<String, Option<toml::Value>>;

#[derive(Debug, thiserror::Error)]
pub enum ParamWriteError {
    #[error(transparent)]
    Read(#[from] PromoteWriteError),
    #[error("{0}")]
    Config(Box<ConfigError>),
    #[error("unknown profile {0:?}")]
    UnknownProfile(String),
    #[error("{} cannot be edited without changing other bytes: {why}", path.display())]
    Unpreservable { path: PathBuf, why: String },
    #[error("cannot {what} {}: {source}", path.display())]
    Io {
        what: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} changed on disk since it was read; nothing was written", .0.display())]
    Changed(PathBuf),
}

impl From<ConfigError> for ParamWriteError {
    fn from(e: ConfigError) -> Self {
        Self::Config(Box::new(e))
    }
}

fn io(what: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> ParamWriteError {
    let path = path.to_path_buf();
    move |source| ParamWriteError::Io { what, path, source }
}

/// A checked edit of one file, not yet written.
#[derive(Debug)]
pub struct Edit {
    /// The file that defines the profile; a link is followed.
    pub path: PathBuf,
    old: String,
    new: String,
}

impl Edit {
    /// `false` when the file holds these values already.
    pub fn changes(&self) -> bool {
        self.old != self.new
    }

    /// The text as it would be written.
    pub fn text(&self) -> &str {
        &self.new
    }

    /// Back the file up (`<name>.bak`) and replace it atomically, keeping its mode. Returns the
    /// backup.
    pub fn commit(&self) -> Result<PathBuf, ParamWriteError> {
        let unchanged = || match std::fs::read_to_string(&self.path) {
            Ok(now) if now == self.old => Ok(()),
            Ok(_) => Err(ParamWriteError::Changed(self.path.clone())),
            Err(e) => Err(io("read", &self.path)(e)),
        };
        unchanged()?;
        let backup = config_files::backup_single(&self.path).map_err(io("back up", &self.path))?;
        unchanged()?;
        config_files::write_atomic(&self.path, &self.new).map_err(io("write", &self.path))?;
        Ok(backup)
    }
}

/// The edit of profile `id` of the v2 config at `config`, or of the `profiles/<id>.toml` beside
/// it that defines the profile.
pub fn plan(config: &Path, id: &str, changes: &Changes, env: Env) -> Result<Edit, ParamWriteError> {
    let reading = promote_write::read(config, env)?;
    let inline = reading
        .text
        .parse::<toml::Table>()
        .is_ok_and(|t| t.get("profiles").and_then(|p| p.get(id)).is_some());
    if !reading.config.profiles.contains_key(id) {
        return Err(ParamWriteError::UnknownProfile(id.to_string()));
    }
    if inline {
        let new = splice(&reading.text, &["profiles", id], changes)
            .map_err(|why| unpreservable(&reading.path, why))?;
        load_v2(&new, config, env)?;
        return Ok(Edit {
            path: reading.path,
            old: reading.text,
            new,
        });
    }
    plan_file(&reading, config, id, changes, env)
}

fn unpreservable(path: &Path, why: String) -> ParamWriteError {
    ParamWriteError::Unpreservable {
        path: path.to_path_buf(),
        why,
    }
}

/// The edit of `profiles/<id>.toml`: the file is one profile, and the config with it must still
/// be valid.
fn plan_file(
    reading: &Reading,
    config: &Path,
    id: &str,
    changes: &Changes,
    env: Env,
) -> Result<Edit, ParamWriteError> {
    let named = config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles")
        .join(format!("{id}.toml"));
    let path = std::fs::canonicalize(&named).map_err(io("read", &named))?;
    let old = std::fs::read_to_string(&path).map_err(io("read", &path))?;
    let new = splice(&old, &[], changes).map_err(|why| unpreservable(&path, why))?;
    let profile: Profile =
        toml::from_str(&new).map_err(|e| unpreservable(&path, e.message().to_string()))?;
    let mut cfg = reading.config.clone();
    cfg.profiles.insert(id.to_string(), profile);
    expand_paths(&mut cfg, &named, env)?;
    validate_v2(&cfg, &named)?;
    Ok(Edit { path, old, new })
}

/// `text` with `changes` made to the table at `table`. The result parses to the old values with
/// exactly these changes, and holds the same comments, or it is refused.
pub fn splice(text: &str, table: &[&str], changes: &Changes) -> Result<String, String> {
    let mut new = text.to_string();
    for (key, value) in changes {
        new = splice_one(&new, table, key, value.as_ref())?;
    }
    let mut wanted: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| e.message().to_string())?;
    let mut at = &mut wanted;
    for name in table {
        at = at
            .get_mut(*name)
            .and_then(toml::Value::as_table_mut)
            .ok_or("the profile has no table in this file")?;
    }
    for (key, value) in changes {
        match value {
            Some(v) => at.insert(key.clone(), v.clone()),
            None => at.remove(key),
        };
    }
    if new.parse::<toml::Table>().ok() != Some(wanted) {
        return Err("the edited text would not read back as the wanted values".into());
    }
    let sorted = |t: &str| {
        let mut all: Vec<String> = toml_comments::comments(t)
            .into_iter()
            .map(|(_, c)| c.to_string())
            .collect();
        all.sort();
        all
    };
    if sorted(text) != sorted(&new) {
        return Err("the edit would lose a comment".into());
    }
    Ok(new)
}

fn splice_one(
    text: &str,
    path: &[&str],
    key: &str,
    value: Option<&toml::Value>,
) -> Result<String, String> {
    let doc = Document::parse(text).map_err(|e| e.message().to_string())?;
    let mut item: &Item = doc.as_item();
    for name in path {
        item = item
            .as_table_like()
            .and_then(|t| t.get(name))
            .ok_or("the profile has no table in this file")?;
    }
    let inline = item.is_inline_table();
    let table = item.as_table_like().ok_or("the profile is not a table")?;
    match (table.get_key_value(key), value) {
        (Some((k, old)), new) => {
            let at = old.span().filter(|_| old.is_value());
            let (Some(k), Some(at)) = (k.span(), at) else {
                return Err(format!("{key} is not written as one value"));
            };
            if !toml_comments::comments(&text[at.clone()]).is_empty() {
                return Err(format!("{key} holds comments inside its value"));
            }
            match new {
                Some(v) => Ok(replaced(text, at, &written(v)?)),
                None if inline => Ok(without_entry(text, k.start..at.end)),
                None => Ok(without_line(text, k.start, at.end)),
            }
        }
        (None, None) => Ok(text.to_string()),
        (None, Some(v)) => inserted(text, table, inline, key, &written(v)?),
    }
}

/// A scalar as TOML writes it.
fn written(v: &toml::Value) -> Result<String, String> {
    match v {
        toml::Value::String(_)
        | toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_) => Ok(v.to_string()),
        _ => Err("only a single value can be written".into()),
    }
}

fn replaced(text: &str, at: Range<usize>, with: &str) -> String {
    format!("{}{with}{}", &text[..at.start], &text[at.end..])
}

/// `entry` cut out of an inline table, with the comma that joined it.
fn without_entry(text: &str, entry: Range<usize>) -> String {
    let after = text[entry.end..].trim_start_matches([' ', '\t']);
    let cut = match after.strip_prefix(',') {
        Some(rest) => entry.start..text.len() - rest.trim_start_matches([' ', '\t']).len(),
        None => {
            let before = text[..entry.start].trim_end_matches([' ', '\t']);
            let start = before.strip_suffix(',').map_or(entry.start, str::len);
            start..entry.end
        }
    };
    replaced(text, cut, "")
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// The end of the line that `at` is in, after its line break.
fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// The line or lines of one entry removed; a comment behind the value stays on its own line.
fn without_line(text: &str, key_start: usize, value_end: usize) -> String {
    let (start, end) = (line_start(text, key_start), line_end(text, value_end));
    let rest = &text[value_end..end];
    let Some(comment) = rest.find('#') else {
        return replaced(text, start..end, "");
    };
    let line = &text[start..key_start];
    let indent = &line[..line.len() - line.trim_start().len()];
    replaced(text, start..end, &format!("{indent}{}", &rest[comment..]))
}

/// A new entry behind the last single value of the table, written the way that one is: with its
/// indent and dotted prefix, or inside the braces of an inline table.
fn inserted(
    text: &str,
    table: &dyn TableLike,
    inline: bool,
    key: &str,
    value: &str,
) -> Result<String, String> {
    let last = table
        .iter()
        .filter(|(_, v)| v.is_value())
        .filter_map(|(name, _)| table.get_key_value(name))
        .filter_map(|(k, v)| Some((k.span()?, v.span()?)))
        .max_by_key(|(_, v)| v.end);
    let (k, v) = last.ok_or("the table has no value to put the new one behind")?;
    if inline {
        return Ok(replaced(text, v.end..v.end, &format!(", {key} = {value}")));
    }
    let prefix = &text[line_start(text, k.start)..k.start];
    let end = line_end(text, v.end);
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lead = if text[..end].ends_with('\n') {
        ""
    } else {
        newline
    };
    let entry = format!("{lead}{prefix}{key} = {value}{newline}");
    Ok(replaced(text, end..end, &entry))
}
