//! Generated router presets on disk (REQ-RT-018/AC2, REQ-CFG-012/AC1).
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// `$XDG_STATE_HOME/lazyllama`, else `~/.local/state/lazyllama`: where presets go. Never a
/// runtime checkout (INV-12) and never the operator's own `router.ini`.
pub fn state_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match env("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s).join("lazyllama"),
        None => PathBuf::from(env("HOME").unwrap_or_default()).join(".local/state/lazyllama"),
    }
}

/// Make `dir` if it is not there, and leave it to its owner alone: what LazyLlama puts in it
/// can hold a credential.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// `bytes` as a new file at `tmp`, mode 0600 whatever the umask or an earlier file says.
pub(super) fn private_new(tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::remove_file(tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Write `text` to `path`: the temp file beside it is synced and renamed over `path`, so a
/// reader sees the old or the new file, never half of one. The previous file is copied to
/// `<path>.bak` first (one backup). A preset can hold a credential: the directory is 0700,
/// and the file, the temp file and the backup are 0600.
pub fn write_atomic_with_backup(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("the preset path has no directory"))?;
    private_dir(dir)?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("the preset path has no file name"))?
        .to_string_lossy();
    let tmp = dir.join(format!("{name}.tmp"));
    private_new(&tmp, text.as_bytes())?;
    if path.exists() {
        // renamed into place: an earlier backup, whatever its mode, is replaced
        let bak_tmp = dir.join(format!("{name}.bak.tmp"));
        private_new(&bak_tmp, &std::fs::read(path)?)?;
        std::fs::rename(&bak_tmp, dir.join(format!("{name}.bak")))?;
    }
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::*;

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn open_to_all(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Verifies: REQ-SEC-006/AC1, REQ-CFG-012/AC1
    #[test]
    fn a_preset_its_backup_and_their_directory_are_the_owners_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("presets");
        let file = dir.join("r-abc.ini");
        let bak = dir.join("r-abc.ini.bak");
        write_atomic_with_backup(&file, "one").unwrap();
        assert_eq!((mode(&dir), mode(&file)), (0o700, 0o600));
        write_atomic_with_backup(&file, "two").unwrap();
        assert_eq!(mode(&bak), 0o600);
        // files of an earlier version, and what a killed write left
        open_to_all(&dir, 0o755);
        open_to_all(&file, 0o644);
        open_to_all(&bak, 0o644);
        std::fs::write(dir.join("r-abc.ini.tmp"), "stale").unwrap();
        open_to_all(&dir.join("r-abc.ini.tmp"), 0o644);
        write_atomic_with_backup(&file, "three").unwrap();
        assert_eq!((mode(&dir), mode(&file), mode(&bak)), (0o700, 0o600, 0o600));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "three");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), "two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }
}
