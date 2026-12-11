//! `profiles/<id>.toml` next to `config.toml` (REQ-CFG-009/AC1).

use super::schema_v2_defs::Profile;
use super::validation::{ConfigError, toml_error};
use std::path::{Path, PathBuf};

/// One profile file: its ID (the file stem), its body, and its location for diagnostics.
pub(crate) struct ProfileFile {
    pub id: String,
    pub profile: Profile,
    pub location: String,
}

/// The `*.toml` files among `entries`, sorted. A failed entry is an error, never a skip (INV-10).
fn toml_paths(
    dir: &Path,
    entries: impl IntoIterator<Item = std::io::Result<PathBuf>>,
) -> Result<Vec<PathBuf>, ConfigError> {
    let mut paths = Vec::new();
    for entry in entries {
        let p = entry.map_err(|e| {
            ConfigError::at(dir, "", "a readable profiles directory", e.to_string())
        })?;
        if p.extension().is_some_and(|x| x == "toml") && p.is_file() {
            paths.push(p);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Read every `*.toml` in `<config dir>/profiles`, sorted by name. No directory: no profiles.
pub(crate) fn read_profile_files(config_file: &Path) -> Result<Vec<ProfileFile>, ConfigError> {
    let dir = config_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles");
    let io_err = |p: &Path, e: std::io::Error| {
        ConfigError::at(p, "", "a readable profile file", e.to_string())
    };
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err(&dir, e)),
    };
    let paths = toml_paths(&dir, rd.map(|r| r.map(|e| e.path())))?;
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
            let de = toml::de::Deserializer::parse(&text)
                .map_err(|e| toml_error(&path, &text, "", &e))?;
            let profile: Profile = serde_path_to_error::deserialize(de).map_err(|e| {
                let key = e.path().to_string();
                toml_error(&path, &text, if key == "." { "" } else { &key }, e.inner())
            })?;
            let name = path
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let id = path
                .file_stem()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            Ok(ProfileFile {
                id,
                profile,
                location: format!("profiles/{name}"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use std::path::PathBuf;

    /// Verifies: REQ-CFG-009/AC1 (INV-10: an unreadable directory entry is an error, not a skip)
    #[test]
    fn a_failed_directory_entry_is_an_error_naming_the_directory() {
        let dir = Path::new("/cfg/profiles");
        let entries = vec![
            Ok(PathBuf::from("/cfg/profiles/a.toml")),
            Err(std::io::Error::other("entry vanished")),
        ];
        let e = toml_paths(dir, entries).unwrap_err();
        assert_eq!(e.file, dir);
        assert!(e.found.contains("entry vanished"), "{e}");
    }

    /// Verifies: REQ-CFG-009/AC1
    #[test]
    fn only_toml_files_are_listed_in_name_order() {
        let d = tempfile::tempdir().unwrap();
        for n in ["b.toml", "a.toml", "c.txt"] {
            std::fs::write(d.path().join(n), "").unwrap();
        }
        let entries = std::fs::read_dir(d.path())
            .unwrap()
            .map(|r| r.map(|e| e.path()));
        let names: Vec<_> = toml_paths(d.path(), entries)
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.toml", "b.toml"]);
    }
}
