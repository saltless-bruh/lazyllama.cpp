//! `profiles/<id>.toml` next to `config.toml` (REQ-CFG-009/AC1).

use super::schema_v2_defs::Profile;
use super::validation::{ConfigError, toml_error};
use std::path::Path;

/// One profile file: its ID (the file stem), its body, and its location for diagnostics.
pub(crate) struct ProfileFile {
    pub id: String,
    pub profile: Profile,
    pub location: String,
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
    let mut paths: Vec<_> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml") && p.is_file())
        .collect();
    paths.sort();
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
