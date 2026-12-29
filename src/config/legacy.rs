//! Old-name fallback after the rename Saltnitor → LazyLlama (REQ-MIG-008, CR-15). Until v1.0 a
//! missing new-name config, secret env var or history file is looked up under the old name, read
//! only, with a deprecation note. This is the one place that knows the old name.

use std::path::{Path, PathBuf};

const OLD_DIR: &str = "saltnitor";
const NEW_DIR: &str = "lazyllama";
const OLD_ENV_PREFIX: &str = "SALTNITOR_";
const NEW_ENV_PREFIX: &str = "LAZYLLAMA_";

/// `<base>/saltnitor/<file>` for a default path `<base>/lazyllama/<file>`; `None` otherwise.
pub fn old_location(new: &Path) -> Option<PathBuf> {
    let file = new.file_name()?;
    let dir = new.parent()?;
    if dir.file_name()? != NEW_DIR {
        return None;
    }
    Some(dir.parent()?.join(OLD_DIR).join(file))
}

/// The path to read: `new` when it exists, else the old-name path when that exists (with a
/// deprecation note naming both), else `new`.
pub fn readable(new: PathBuf, what: &str, notes: &mut Vec<String>) -> PathBuf {
    if new.exists() {
        return new;
    }
    match old_location(&new).filter(|old| old.exists()) {
        Some(old) => {
            notes.push(format!(
                "{what}: using the old location {} because {} does not exist; move it there (deprecated until v1.0, REQ-MIG-008)",
                old.display(),
                new.display()
            ));
            old
        }
        None => new,
    }
}

/// The non-empty value of env var `name`; when `name` is `LAZYLLAMA_*` and unset or empty, the
/// value of the matching `SALTNITOR_*` var, with a deprecation note (REQ-MIG-008/AC2).
pub fn env_value(
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
    notes: &mut Vec<String>,
) -> Option<String> {
    if let Some(v) = env(name).filter(|v| !v.is_empty()) {
        return Some(v);
    }
    let old = format!("{OLD_ENV_PREFIX}{}", name.strip_prefix(NEW_ENV_PREFIX)?);
    let v = env(&old).filter(|v| !v.is_empty())?;
    notes.push(format!(
        "{name} is unset; using the old variable {old} (deprecated until v1.0, REQ-MIG-008)"
    ));
    Some(v)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Verifies: REQ-MIG-008/AC2
    #[test]
    fn new_env_name_wins_and_old_name_is_a_noted_fallback() {
        let mut notes = Vec::new();
        let both = env(&[("LAZYLLAMA_KEY", "new"), ("SALTNITOR_KEY", "old")]);
        assert_eq!(
            env_value("LAZYLLAMA_KEY", &both, &mut notes).as_deref(),
            Some("new")
        );
        assert!(notes.is_empty());
        let old_only = env(&[("LAZYLLAMA_KEY", ""), ("SALTNITOR_KEY", "old")]);
        assert_eq!(
            env_value("LAZYLLAMA_KEY", &old_only, &mut notes).as_deref(),
            Some("old")
        );
        assert!(notes[0].contains("SALTNITOR_KEY") && notes[0].contains("deprecated"));
        let mut n2 = Vec::new();
        assert_eq!(
            env_value("OTHER_KEY", &env(&[("SALTNITOR_KEY", "x")]), &mut n2),
            None
        );
        assert_eq!(env_value("LAZYLLAMA_NONE", &env(&[]), &mut n2), None);
        assert!(n2.is_empty());
    }

    /// Verifies: REQ-MIG-008/AC1, REQ-MIG-008/AC3
    #[test]
    fn old_location_is_used_only_when_the_new_one_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("lazyllama/history");
        let old = dir.path().join("saltnitor/history");
        let mut notes = Vec::new();
        assert_eq!(readable(new.clone(), "history", &mut notes), new);
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(&old, "x").unwrap();
        assert_eq!(readable(new.clone(), "history", &mut notes), old);
        assert!(notes[0].contains("deprecated"));
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&new, "y").unwrap();
        assert_eq!(readable(new.clone(), "history", &mut Vec::new()), new);
        assert_eq!(old_location(Path::new("/x/other/config.toml")), None);
    }
}
