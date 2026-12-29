//! Interrogator console history file (REQ-TUI-007/AC3, REQ-ERR-005/AC1).
use super::presets::{private_dir, private_new};
use std::path::PathBuf;

/// `$XDG_STATE_HOME/lazyllama/history`, else `~/.local/state/lazyllama/history` (REQ-TUI-007/AC3).
pub fn history_path(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match env("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s).join("lazyllama/history"),
        None => {
            PathBuf::from(env("HOME").unwrap_or_default()).join(".local/state/lazyllama/history")
        }
    }
}

/// Write the console history, creating its directory. `Err` is the operator-facing reason
/// (REQ-ERR-005/AC1): a history that cannot be saved must not vanish silently. What the
/// operator typed can be a credential: the file is 0600 and its directory 0700.
pub fn save_history(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        private_dir(dir)
            .map_err(|e| format!("cannot create history directory {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    private_new(&tmp, content.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("cannot write history {}: {e}", path.display()))
}

/// The saved history lines (blank lines dropped); empty when the file is missing or unreadable.
pub fn load_history(path: &std::path::Path) -> Vec<String> {
    let mut lines = Vec::new();
    if let Ok(content) = std::fs::read_to_string(path) {
        for line in content.lines() {
            if !line.trim().is_empty() {
                lines.push(line.to_string());
            }
        }
    }
    lines
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Verifies: REQ-SEC-006/AC1, REQ-TUI-007/AC3
    ///
    /// What the operator typed can be a credential.
    #[test]
    fn the_history_is_the_owners_alone() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("lazyllama/history");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        save_history(&file, "one").unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_history(&file, "two").unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(load_history(&file), ["two"]);
    }
}
