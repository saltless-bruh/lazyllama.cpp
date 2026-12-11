//! Generated router presets on disk (REQ-RT-018/AC2, REQ-CFG-012/AC1).
use std::io::Write;
use std::path::{Path, PathBuf};

/// `$XDG_STATE_HOME/lazyllama`, else `~/.local/state/lazyllama`: where presets go. Never a
/// runtime checkout (INV-12) and never the operator's own `router.ini`.
pub fn state_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match env("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s).join("lazyllama"),
        None => PathBuf::from(env("HOME").unwrap_or_default()).join(".local/state/lazyllama"),
    }
}

/// Write `text` to `path`: the temp file beside it is synced and renamed over `path`, so a
/// reader sees the old or the new file, never half of one. The previous file is copied to
/// `<path>.bak` first (one backup).
pub fn write_atomic_with_backup(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the preset path has no directory"))?;
    std::fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("the preset path has no file name"))?
        .to_string_lossy();
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if path.exists() {
        std::fs::copy(path, dir.join(format!("{name}.bak")))?;
    }
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
}
