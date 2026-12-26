//! `runtime promote`: the file side (REQ-RT-013/AC2, REQ-CFG-012). The build keys of the
//! candidate are written into the target's table with `toml_edit`, the replaced ones are kept
//! in `[runtimes.<target>.previous]`, and every other byte stays. The write is atomic, after a
//! numbered backup, and only when the new text reads back as a valid v2 config and the file is
//! still the one that was read.
use super::loader::{Env, load_v2};
use super::schema_v2::ConfigV2;
use super::schema_v2_defs::RuntimeDef;
use super::toml_comments;
use super::validation::ConfigError;
use crate::storage::config_files;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

/// The keys of a runtime that say which build it is. `type`, `env`, `channel` and
/// `preset_globals` stay with the target.
const BUILD_KEYS: [&str; 7] = [
    "server",
    "bench",
    "moe_trace",
    "root",
    "branch",
    "repository",
    "capability_overrides",
];

#[derive(Debug, thiserror::Error)]
pub enum PromoteWriteError {
    #[error("{0}")]
    Config(Box<ConfigError>),
    #[error("cannot {what} {}: {source}", path.display())]
    Io {
        what: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is a v1 config: run `lazyllama config migrate` first", .0.display())]
    NotV2(PathBuf),
    #[error("{} cannot be rewritten without changing other bytes: {why}", path.display())]
    Unpreservable { path: PathBuf, why: String },
    #[error(
        "promotion would delete the comment on line {line} of {}: give the target a \
         [runtimes.<id>] header of its own",
        path.display()
    )]
    LostComment { path: PathBuf, line: usize },
    #[error("{} changed on disk while it was promoted; nothing was written", .0.display())]
    Changed(PathBuf),
}

impl From<ConfigError> for PromoteWriteError {
    fn from(e: ConfigError) -> Self {
        Self::Config(Box::new(e))
    }
}

/// The config file as read: its text and what it means.
#[derive(Debug)]
pub struct Reading {
    /// The real file: a link is followed, so the link stays a link.
    pub path: PathBuf,
    /// The path as it was named: `profiles/` lies beside it, as the loader has it.
    named: PathBuf,
    pub text: String,
    pub config: ConfigV2,
}

fn io(what: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> PromoteWriteError {
    let path = path.to_path_buf();
    move |source| PromoteWriteError::Io { what, path, source }
}

pub fn read(named: &Path, env: Env) -> Result<Reading, PromoteWriteError> {
    let named = named.to_path_buf();
    let path = std::fs::canonicalize(&named).map_err(io("read", &named))?;
    let text = std::fs::read_to_string(&path).map_err(io("read", &path))?;
    let v2 = text
        .parse::<toml::Table>()
        .is_ok_and(|t| t.get("schema_version").and_then(toml::Value::as_integer) == Some(2));
    if !v2 {
        return Err(PromoteWriteError::NotV2(path));
    }
    let config = load_v2(&text, &named, env)?;
    Ok(Reading {
        path,
        named,
        text,
        config,
    })
}

/// The new text of the config, checked, not yet written.
#[derive(Debug)]
pub struct Rewrite {
    path: PathBuf,
    old: String,
    new: String,
}

impl Rewrite {
    /// `false` when the target has the candidate's build already.
    pub fn changes(&self) -> bool {
        self.old != self.new
    }
}

fn build_of(d: &RuntimeDef) -> impl PartialEq + '_ {
    (
        &d.server,
        &d.bench,
        &d.moe_trace,
        &d.root,
        &d.branch,
        &d.repository,
        &d.capability_overrides,
    )
}

/// An item as a value with default spacing; a sub-table becomes an inline table.
fn plain(item: &Item) -> Option<Value> {
    let was_table = item.is_table();
    let mut v = item.clone().into_value().ok()?;
    if was_table && let Some(t) = v.as_inline_table_mut() {
        t.fmt();
    }
    v.decor_mut().clear();
    Some(v)
}

/// Do two items mean the same, however they are written?
fn same(a: &Item, b: &Item) -> bool {
    let read = |i: &Item| plain(i).and_then(|v| format!("x = {v}").parse::<toml::Table>().ok());
    read(a) == read(b)
}

/// Remove `key`, keeping the comment lines above it: they move to the next value, or behind the
/// one before.
fn remove_keeping_comments(table: &mut dyn TableLike, key: &str) {
    let above = table
        .key(key)
        .and_then(|k| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
        .filter(|p| p.contains('#'))
        .map(str::to_string);
    let values: Vec<String> = table
        .iter()
        .filter(|(_, v)| v.is_value())
        .map(|(k, _)| k.to_string())
        .collect();
    let at = values.iter().position(|k| k == key);
    table.remove(key);
    let (Some(above), Some(at)) = (above, at) else {
        return;
    };
    if let Some(mut next) = values.get(at + 1).and_then(|k| table.key_mut(k)) {
        let own = next.leaf_decor().prefix().and_then(|p| p.as_str());
        let joined = format!("{above}{}", own.unwrap_or_default());
        next.leaf_decor_mut().set_prefix(joined);
    } else if let Some(prev) = at
        .checked_sub(1)
        .and_then(|i| table.get_mut(&values[i]))
        .and_then(Item::as_value_mut)
    {
        let own = prev.decor().suffix().and_then(|s| s.as_str());
        let joined = format!(
            "{}\n{}",
            own.unwrap_or_default(),
            above.trim_end_matches('\n')
        );
        prev.decor_mut().set_suffix(joined);
    }
}

fn set(table: &mut dyn TableLike, key: &str, new: &Item) {
    let Some(mut value) = plain(new) else {
        return;
    };
    match table.get_mut(key) {
        Some(old) if same(old, new) => {}
        Some(old @ Item::Value(_)) => {
            if let Some(v) = old.as_value() {
                *value.decor_mut() = v.decor().clone();
            }
            *old = Item::Value(value);
        }
        _ => {
            table.remove(key);
            table.insert(key, Item::Value(value));
        }
    }
}

fn edit(doc: &mut DocumentMut, candidate: &str, target: &str) -> Result<(), &'static str> {
    let runtimes = doc
        .get_mut("runtimes")
        .and_then(Item::as_table_like_mut)
        .ok_or("there is no [runtimes] table")?;
    let source = runtimes
        .get(candidate)
        .and_then(Item::as_table_like)
        .ok_or("the candidate has no table in this file")?;
    let new: Vec<(&str, Option<Item>)> = BUILD_KEYS
        .iter()
        .map(|k| (*k, source.get(k).cloned()))
        .collect();
    let item = runtimes
        .get_mut(target)
        .ok_or("the target has no table in this file")?;
    // a target that has this build already keeps its `previous`: the way back stays
    let has_it = item.as_table_like().is_some_and(|t| {
        new.iter().all(|(key, new)| match (t.get(key), new) {
            (Some(old), Some(new)) => same(old, new),
            (old, new) => old.is_none() && new.is_none(),
        })
    });
    if has_it {
        return Ok(());
    }
    let inline = !item.is_table();
    let table = item
        .as_table_like_mut()
        .ok_or("the target is not a table")?;
    let mut previous = Table::new();
    for key in BUILD_KEYS {
        if let Some(v) = table.get(key).and_then(plain) {
            previous.insert(key, Item::Value(v));
        }
    }
    for (key, item) in &new {
        match item {
            Some(item) => set(table, key, item),
            None => remove_keeping_comments(table, key),
        }
    }
    match table.get_mut("previous") {
        // the table stays where it is, with its new content
        Some(Item::Table(old)) => {
            old.clear();
            for (k, v) in previous.iter() {
                old.insert(k, v.clone());
            }
        }
        _ => {
            table.remove("previous");
            let value = if inline {
                Item::Value(Value::InlineTable(previous.into_inline_table()))
            } else {
                Item::Table(previous)
            };
            table.insert("previous", value);
        }
    }
    Ok(())
}

/// Do two texts give equal values everywhere but in the keys of `[runtimes.<target>]` that a
/// promotion changes? Guards the line-based edit of the comments.
fn only_the_build_changed(old: &str, new: &str, target: &str) -> bool {
    let rest = |text: &str| {
        let mut all = text.parse::<toml::Table>().ok()?;
        let runtimes = all.get_mut("runtimes")?.as_table_mut()?;
        let table = runtimes.get_mut(target)?.as_table_mut()?;
        for key in BUILD_KEYS.iter().chain(&["previous"]) {
            table.remove(*key);
        }
        Some(all)
    };
    rest(old).is_some_and(|a| rest(new) == Some(a))
}

/// The config of `reading` with the candidate's build in the target.
pub fn rewrite(
    reading: &Reading,
    candidate: &str,
    target: &str,
    env: Env,
) -> Result<Rewrite, PromoteWriteError> {
    let path = &reading.path;
    let refuse = |why: &str| PromoteWriteError::Unpreservable {
        path: path.clone(),
        why: why.to_string(),
    };
    let mut doc: DocumentMut = reading
        .text
        .parse()
        .map_err(|e: toml_edit::TomlError| refuse(&e.to_string()))?;
    if doc.to_string() != reading.text {
        return Err(refuse(
            "the editor does not reproduce this file byte for byte (CRLF line ends?)",
        ));
    }
    edit(&mut doc, candidate, target).map_err(refuse)?;
    let new = toml_comments::keep_all(&reading.text, &doc.to_string(), target).map_err(|line| {
        PromoteWriteError::LostComment {
            path: path.clone(),
            line,
        }
    })?;
    if !only_the_build_changed(&reading.text, &new, target) {
        return Err(refuse(&format!(
            "the new text would change another value of the file; if a multi-line string holds \
             the target's header, remove the line `[runtimes.{target}]` from that string, then \
             promote again"
        )));
    }
    let back = load_v2(&new, &reading.named, env)?;
    let wanted = reading.config.runtimes.get(candidate).map(build_of);
    if wanted.is_none() || back.runtimes.get(target).map(build_of) != wanted {
        return Err(refuse(
            "the new target would not resolve to the candidate's build",
        ));
    }
    Ok(Rewrite {
        path: path.clone(),
        old: reading.text.clone(),
        new,
    })
}

/// Back the file up and replace it. Returns the backup.
pub fn commit(r: &Rewrite) -> Result<PathBuf, PromoteWriteError> {
    let unchanged = || match std::fs::read_to_string(&r.path) {
        Ok(now) if now == r.old => Ok(()),
        Ok(_) => Err(PromoteWriteError::Changed(r.path.clone())),
        Err(e) => Err(io("read", &r.path)(e)),
    };
    unchanged()?;
    let dir = r
        .path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = r
        .path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let backup = config_files::backup_numbered(&r.path, dir, &format!("{name}.promote.bak"))
        .map_err(io("back up", &r.path))?;
    unchanged()?;
    config_files::write_atomic(&r.path, &r.new).map_err(io("write", &r.path))?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    const FILE: &str = r#"# head
schema_version = 2
[runtimes.stable]
type = "llama.cpp"
# the binary
server = "~/a/llama-server" # trailing
# only the old build has a bench
bench = "~/a/llama-bench"
env = { X = "1" }
# last words

[runtimes.testing]
type = "llama.cpp"
server = "$HOME/b/llama-server"
branch = 'perf'

[runtimes.testing.capability_overrides]
cpu_moe = true

# the profile
[profiles.p]
runtime = "stable"
model = "/m.gguf"
"#;

    fn home(k: &str) -> Option<String> {
        (k == "HOME").then(|| "/home/t".to_string())
    }

    fn file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.toml");
        std::fs::write(&p, text).unwrap();
        (d, p)
    }

    /// Verifies: REQ-RT-013/AC2, REQ-CFG-012/AC2
    #[test]
    fn raw_values_move_and_comments_stay() {
        let (_d, path) = file(FILE);
        let r = read(&path, &home).unwrap();
        let new = rewrite(&r, "testing", "stable", &home).unwrap();
        let text = &new.new;
        for kept in [
            "# head\n",
            "# the binary\nserver = \"$HOME/b/llama-server\" # trailing\n",
            "# only the old build has a bench\nenv = { X = \"1\" }",
            "# last words\n",
            "# the profile\n[profiles.p]",
            "branch = 'perf'",
            "capability_overrides = { cpu_moe = true }",
            "[runtimes.stable.previous]\nserver = \"~/a/llama-server\"\nbench = \"~/a/llama-bench\"\n",
        ] {
            assert!(text.contains(kept), "{kept:?} missing:\n{text}");
        }
        assert!(
            !text.contains("\nbench = \"~/a/llama-bench\"\nenv"),
            "{text}"
        );
        // the candidate's table is byte for byte what it was
        let testing = &FILE[FILE.find("[runtimes.testing]").unwrap()..];
        assert!(text.contains(testing), "{text}");
    }

    /// Verifies: REQ-CFG-012/AC1
    #[test]
    fn a_file_that_changed_since_it_was_read_is_not_written() {
        let (_d, path) = file(FILE);
        let r = read(&path, &home).unwrap();
        let new = rewrite(&r, "testing", "stable", &home).unwrap();
        let edited = format!("{FILE}# an edit by the operator\n");
        std::fs::write(&path, &edited).unwrap();
        assert!(matches!(commit(&new), Err(PromoteWriteError::Changed(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    /// Verifies: REQ-RT-013/AC2
    #[test]
    fn a_v1_file_is_refused_with_the_command_that_migrates_it() {
        let (_d, path) = file("port = 9000\n");
        let e = read(&path, &home).unwrap_err().to_string();
        assert!(e.contains("config migrate"), "{e}");
    }

    const COMMENTED: &str = r#"schema_version = 2
# above the target
[runtimes.stable] # on the header
type = "llama.cpp"
server = "/a/llama-server"
bench = "/a/bench" # bench note
# why this override
[runtimes.stable.capability_overrides] # override header
# inner note
cpu_moe = true # why true
# above previous
[runtimes.stable.previous]
# a hand note about the way back
server = "/z/llama-server" # old one

[runtimes.testing]
type = "llama.cpp"
server = "/b/llama-server"
"#;

    /// Verifies: REQ-CFG-012/AC2
    #[test]
    fn no_comment_of_the_target_is_lost() {
        let (_d, path) = file(COMMENTED);
        let r = read(&path, &home).unwrap();
        let new = rewrite(&r, "testing", "stable", &home).unwrap().new;
        for c in [
            "# above the target",
            "# on the header",
            "# bench note",
            "# why this override",
            "# override header",
            "# inner note",
            "# why true",
            "# above previous",
            "# a hand note about the way back",
            "# old one",
        ] {
            assert!(new.contains(c), "{c:?} lost:\n{new}");
        }
    }

    /// The header search is line by line: a string that holds the header must not get the
    /// comments.
    ///
    /// Verifies: REQ-CFG-012/AC2
    #[test]
    fn a_header_inside_a_string_is_refused_rather_than_written_into() {
        let text = COMMENTED.replacen(
            "schema_version = 2\n",
            "schema_version = 2\n[profiles.q]\nruntime = \"testing\"\nmodel = \"/q\"\n\
             description = \"\"\"\n[runtimes.stable]\n\"\"\"\n",
            1,
        );
        let (_d, path) = file(&text);
        let r = read(&path, &home).unwrap();
        match rewrite(&r, "testing", "stable", &home) {
            Err(PromoteWriteError::Unpreservable { why, .. }) => {
                assert!(why.contains("other value"), "{why}");
                assert!(why.contains("remove the line `[runtimes.stable]`"), "{why}");
            }
            other => panic!("not refused: {other:?}"),
        }
    }

    /// A runtimes table written inline has no place for the comments it would lose.
    ///
    /// Verifies: REQ-CFG-012/AC2
    #[test]
    fn a_target_without_a_header_is_refused_rather_than_stripped() {
        let text = "schema_version = 2\n[runtimes]\n\
                    stable.type = \"llama.cpp\"\nstable.server = \"/a/s\"\n\
                    stable.bench = \"/a/b\" # keep me\n\
                    testing.type = \"llama.cpp\"\ntesting.server = \"/b/s\"\n";
        let (_d, path) = file(text);
        let r = read(&path, &home).unwrap();
        match rewrite(&r, "testing", "stable", &home) {
            Ok(w) => assert!(w.new.contains("# keep me"), "{}", w.new),
            Err(e) => assert!(e.to_string().contains("line 5"), "{e}"),
        }
    }

    /// The profiles beside the file that was named, not beside what it links to.
    ///
    /// Verifies: REQ-RT-013/AC2
    #[test]
    fn a_linked_config_reads_the_profiles_beside_the_link() {
        let d = tempfile::tempdir().unwrap();
        let (real, seen) = (d.path().join("real"), d.path().join("seen"));
        std::fs::create_dir_all(real.clone()).unwrap();
        std::fs::create_dir_all(seen.join("profiles")).unwrap();
        std::fs::create_dir_all(real.join("profiles")).unwrap();
        std::fs::write(real.join("config.toml"), FILE).unwrap();
        // beside the real file: the same id again, which would make that reading invalid
        std::fs::write(
            real.join("profiles/p.toml"),
            "runtime = \"stable\"\nmodel = \"/m\"\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(real.join("config.toml"), seen.join("config.toml")).unwrap();
        let r = read(&seen.join("config.toml"), &home).unwrap();
        let new = rewrite(&r, "testing", "stable", &home).unwrap();
        commit(&new).unwrap();
        let link = std::fs::symlink_metadata(seen.join("config.toml")).unwrap();
        assert!(link.file_type().is_symlink());
    }

    fn comment(on: bool, id: &str, out: &mut Vec<String>) -> String {
        if !on {
            return String::new();
        }
        out.push(format!("# c-{id}"));
        format!("# c-{id}")
    }

    fn line(on: bool, id: &str, out: &mut Vec<String>) -> String {
        let c = comment(on, id, out);
        if c.is_empty() { c } else { c + "\n" }
    }

    proptest::proptest! {
        /// Verifies: REQ-CFG-012/AC2
        #[test]
        fn every_comment_survives_and_other_tables_keep_their_bytes(
            on in proptest::collection::vec(proptest::bool::ANY, 16),
            old in proptest::collection::vec(proptest::bool::ANY, 4),
            new in proptest::collection::vec(proptest::bool::ANY, 3),
            string in 0..3usize,
        ) {
            let mut want = Vec::new();
            let c = &mut want;
            // a multi-line string above the target: plain, or one that looks like its header
            let inside = ["", "# no comment\n[runtimes.other]", "[runtimes.stable]"][string];
            let note = if inside.is_empty() {
                String::new()
            } else {
                format!(
                    "[profiles.q]\nruntime = \"testing\"\nmodel = \"/q\"\n\
                     description = \"\"\"\n{inside}\n\"\"\"\n\n"
                )
            };
            let prefix = format!("{}schema_version = 2\n\n{note}", line(on[0], "top", c));
            let mut target = format!(
                "{}[runtimes.stable] {}\ntype = \"llama.cpp\" {}\n{}server = \"/a/s\" {}\n",
                line(on[1], "before", c), comment(on[2], "header", c),
                comment(on[3], "type", c), line(on[4], "server-above", c),
                comment(on[5], "server", c));
            if old[0] {
                target += &format!("{}bench = \"/a/b\" {}\n", line(on[6], "bench-above", c),
                    comment(on[7], "bench", c));
            }
            if old[1] {
                target += &format!("root = \"/a\" {}\n", comment(on[8], "root", c));
            }
            if old[2] {
                target += &format!("{}[runtimes.stable.capability_overrides] {}\n{}cpu_moe = true {}\n",
                    line(on[9], "sub-above", c), comment(on[10], "sub", c),
                    line(on[11], "inner", c), comment(on[12], "flag", c));
            }
            if old[3] {
                target += &format!("{}[runtimes.stable.previous]\n{}server = \"/z/s\" {}\n",
                    line(on[13], "prev-above", c), line(on[14], "prev-inner", c),
                    comment(on[15], "prev", c));
            }
            let mut suffix = "\n[runtimes.testing] # theirs\ntype = \"llama.cpp\"\nserver = \"/b/s\"\n".to_string();
            if new[0] { suffix += "bench = \"/b/b\"\n"; }
            if new[1] { suffix += "root = \"/b\" # their root\n"; }
            if new[2] { suffix += "capability_overrides = { cpu_moe = false }\n"; }
            let text = format!("{prefix}{target}{suffix}");
            let (_d, path) = file(&text);
            let r = read(&path, &home).unwrap();
            let out = match rewrite(&r, "testing", "stable", &home) {
                Ok(w) => w.new,
                // only the look-alike header may stop it, and then nothing is written
                Err(e) => {
                    proptest::prop_assert_eq!(string, 2, "{}", e);
                    return Ok(());
                }
            };
            for c in &want {
                proptest::prop_assert!(out.contains(c.as_str()), "{c:?} lost:\n{text}\n---\n{out}");
            }
            proptest::prop_assert!(out.starts_with(&prefix), "{out}");
            proptest::prop_assert!(out.ends_with(&suffix), "{out}");
        }
    }
}
