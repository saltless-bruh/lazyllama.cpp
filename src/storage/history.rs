//! Interrogator console history file (REQ-TUI-007/AC3, REQ-ERR-005/AC1).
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
/// (REQ-ERR-005/AC1): a history that cannot be saved must not vanish silently.
pub fn save_history(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create history directory {}: {e}", dir.display()))?;
    }
    std::fs::write(path, content)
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
