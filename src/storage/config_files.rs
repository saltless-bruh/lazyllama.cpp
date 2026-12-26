//! Config files on disk: numbered backups and atomic replacement (REQ-CFG-012/AC1). Used by
//! `config migrate`; the preset writer has its own single-`.bak` rule in `presets`.
use std::io::Write;
use std::path::{Path, PathBuf};

/// Copy `src` to a new file `dest_dir/<name>` where `name` is `stem`, then `stem.1`, `stem.2`…
/// whichever is free first. An existing backup is never overwritten.
pub fn backup_numbered(src: &Path, dest_dir: &Path, stem: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let bytes = std::fs::read(src)?;
    let mode = std::fs::metadata(src)?.permissions().mode() & 0o777;
    for n in 0u32.. {
        let name = if n == 0 {
            stem.to_string()
        } else {
            format!("{stem}.{n}")
        };
        let dest = dest_dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(mut f) => {
                f.set_permissions(std::fs::Permissions::from_mode(mode))?;
                f.write_all(&bytes)?;
                f.sync_all()?;
                return Ok(dest);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free backup name"))
}

/// Keep one copy of `src` beside it as `<name>.bak`, with `src`'s mode; an earlier one is
/// replaced (REQ-CFG-012/AC1). The rename means a link at that name is never written through.
pub fn backup_single(src: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let name = src
        .file_name()
        .ok_or_else(|| std::io::Error::other("the config path has no file name"))?
        .to_string_lossy();
    let dest = src.with_file_name(format!("{name}.bak"));
    let tmp = src.with_file_name(format!(".{name}.bak.{}.tmp", std::process::id()));
    let bytes = std::fs::read(src)?;
    let mode = std::fs::metadata(src)?.permissions().mode() & 0o777;
    let written = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &dest)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp); // ignored: the write error is what is reported
    }
    written.map(|()| dest)
}

/// Replace `path` with `text`: a temp file in the same directory is written with `path`'s mode,
/// synced and renamed over it, then the directory is synced. A reader sees the old or the new
/// file, never half of one.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("the config path has no file name"))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mode = std::fs::metadata(path).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let written = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::File::open(dir)?.sync_all()
}
