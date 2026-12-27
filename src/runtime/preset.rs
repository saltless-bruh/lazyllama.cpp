//! The router preset INI generated from the TOML profiles (REQ-RT-018, DEC-04). The text is
//! deterministic: sections and keys are sorted, so the same profiles in any order give the same
//! bytes. It is written into the state dir, never into a runtime checkout and never over the
//! operator's own `router.ini`.
use super::resolved::ResolvedArgs;
use std::path::{Path, PathBuf};

/// What the router's preset file has, as far as a capture of the real router shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresetFormat {
    /// A first `version = N` line, for a runtime that wants one.
    pub version: Option<u32>,
    /// A `[*]` section of defaults. Without it the globals are written into every section.
    pub globals_section: bool,
}

impl PresetFormat {
    /// The upstream router: `[*]` defaults and model sections, no version line. This is the
    /// format of `tests/fixtures/router/known-good.ini`, the operator's working preset.
    pub const UPSTREAM_ROUTER: PresetFormat = PresetFormat {
        version: None,
        globals_section: true,
    };
}

/// One model section: the profile id (the section name and the model id callers use), the
/// model file and the model-scope params.
#[derive(Debug, Clone, Copy)]
pub struct PresetEntry<'a> {
    pub id: &'a str,
    pub model: &'a Path,
    pub args: &'a ResolvedArgs,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PresetError {
    #[error("preset section name {0:?} is empty or has a bracket or a control character")]
    BadSection(String),
    #[error("preset key {0:?} is empty or has a space, `=`, `;`, `#` or a control character")]
    BadKey(String),
    #[error("the value of preset key {key:?} has a line break or another control character")]
    BadValue { key: String },
    #[error("section {section:?} gives the key {key:?} twice; the router would keep only one")]
    DuplicateKey { section: String, key: String },
    #[error("two preset entries have the section name {0:?}")]
    DuplicateSection(String),
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn check_key(k: &str) -> Result<(), PresetError> {
    if k.is_empty()
        || has_control(k)
        || k.chars()
            .any(|c| c.is_whitespace() || matches!(c, '=' | ';' | '#'))
    {
        return Err(PresetError::BadKey(k.into()));
    }
    Ok(())
}

fn check_pair(k: &str, v: &str) -> Result<(), PresetError> {
    check_key(k)?;
    if has_control(v) {
        return Err(PresetError::BadValue { key: k.into() });
    }
    Ok(())
}

fn section(out: &mut String, name: &str, pairs: &std::collections::BTreeMap<&str, &str>) {
    out.push_str(&format!("[{name}]\n"));
    for (k, v) in pairs {
        out.push_str(&format!("{k} = {v}\n"));
    }
    out.push('\n');
}

/// The preset text. A key of a section wins over the same key in `globals`; within one section
/// two equal keys are an error (the router would keep one and drop the other). Section names
/// must be unique.
pub fn render(
    format: PresetFormat,
    entries: &[PresetEntry<'_>],
    globals: &[(String, String)],
) -> Result<String, PresetError> {
    use std::collections::BTreeMap;
    let mut defaults: BTreeMap<&str, &str> = BTreeMap::new();
    for (k, v) in globals {
        check_pair(k, v)?;
        defaults.insert(k, v);
    }
    let mut sections: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    let model_texts: Vec<String> = entries
        .iter()
        .map(|e| e.model.to_string_lossy().into_owned())
        .collect();
    for (e, model) in entries.iter().zip(&model_texts) {
        if e.id.is_empty() || has_control(e.id) || e.id.contains(['[', ']']) {
            return Err(PresetError::BadSection(e.id.into()));
        }
        let mut keys: BTreeMap<&str, &str> = BTreeMap::new();
        if !format.globals_section {
            keys.extend(defaults.iter().map(|(k, v)| (*k, *v)));
        }
        let mut own: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        for (k, v) in e
            .args
            .preset
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([("model", model.as_str())])
        {
            check_pair(k, v)?;
            if !own.insert(k) {
                return Err(PresetError::DuplicateKey {
                    section: e.id.into(),
                    key: k.into(),
                });
            }
            keys.insert(k, v);
        }
        if sections.insert(e.id, keys).is_some() {
            return Err(PresetError::DuplicateSection(e.id.into()));
        }
    }
    let mut out = String::new();
    if let Some(v) = format.version {
        out.push_str(&format!("version = {v}\n\n"));
    }
    if format.globals_section && !defaults.is_empty() {
        section(&mut out, "*", &defaults);
    }
    for (name, keys) in &sections {
        section(&mut out, name, keys);
    }
    Ok(out)
}

/// Where the preset of a runtime and an env group lives: `<state>/presets/<runtime>-<hash8>.ini`.
pub fn preset_path(state_dir: &Path, runtime: &str, env_hash: &str) -> std::io::Result<PathBuf> {
    let bad_name = runtime.is_empty()
        || runtime.starts_with('.')
        || runtime.contains(['/', '\\'])
        || has_control(runtime);
    let short: String = env_hash.chars().take(8).collect();
    if bad_name || short.is_empty() || !short.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("bad runtime id {runtime:?} or env hash {env_hash:?} for a preset file name"),
        ));
    }
    Ok(state_dir
        .join("presets")
        .join(format!("{runtime}-{short}.ini")))
}

/// Write `text` to the preset file, atomically with one `.bak` (REQ-CFG-012/AC1). The disk
/// work lives in `storage` (REQ-ARCH-003/AC2).
pub fn write(
    state_dir: &Path,
    runtime: &str,
    env_hash: &str,
    text: &str,
) -> std::io::Result<PathBuf> {
    let path = preset_path(state_dir, runtime, env_hash)?;
    crate::storage::presets::write_atomic_with_backup(&path, text)?;
    Ok(path)
}

/// [`write`], off the async workers: it syncs to disk.
pub(super) async fn write_off_worker(
    state_dir: &Path,
    runtime: &str,
    env_hash: &str,
    text: &str,
) -> std::io::Result<PathBuf> {
    let state_dir = state_dir.to_path_buf();
    let (runtime, env_hash, text) = (runtime.to_string(), env_hash.to_string(), text.to_string());
    crate::storage::off_worker::off_worker(move || write(&state_dir, &runtime, &env_hash, &text))
        .await
}
