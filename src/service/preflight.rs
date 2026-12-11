//! Pre-flight dependency check: the Linux tools Saltnitor shells out to must be on `PATH`.
use super::error::ServiceError;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Err with the missing-dependency message when `journalctl`, `ss` or `systemctl` is absent.
pub fn check_dependencies() -> Result<(), ServiceError> {
    let required_cmds = ["journalctl", "ss", "systemctl"];
    let path = std::env::var_os("PATH");
    let missing: Vec<String> = required_cmds
        .into_iter()
        .filter(|cmd| !find_in_path(cmd, path.as_deref()))
        .map(String::from)
        .collect();

    if !missing.is_empty() {
        return Err(ServiceError::MissingDependencies(missing));
    }
    Ok(())
}

/// True when `cmd` is a regular file with any execute bit in some `path` entry.
/// Empty entries are skipped; `None` (unset `PATH`) is false.
pub(crate) fn find_in_path(cmd: &str, path: Option<&std::ffi::OsStr>) -> bool {
    let Some(path) = path else {
        return false;
    };
    std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| is_executable_file(&dir.join(cmd)))
}

fn is_executable_file(p: &Path) -> bool {
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::find_in_path;
    use std::os::unix::fs::PermissionsExt;

    fn tool_with_mode(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("tool");
        std::fs::write(&f, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn find_in_path_finds_an_executable() {
        let dir = tool_with_mode(0o755);
        assert!(find_in_path("tool", Some(dir.path().as_os_str())));
    }

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn find_in_path_ignores_a_non_executable_file() {
        let dir = tool_with_mode(0o644);
        assert!(!find_in_path("tool", Some(dir.path().as_os_str())));
    }

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn find_in_path_skips_empty_entries() {
        let dir = tool_with_mode(0o755);
        let joined = std::env::join_paths(["", dir.path().to_str().unwrap()]).unwrap();
        assert!(find_in_path("tool", Some(joined.as_os_str())));
    }

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn find_in_path_without_path_is_false() {
        assert!(!find_in_path("sh", None));
    }
}
