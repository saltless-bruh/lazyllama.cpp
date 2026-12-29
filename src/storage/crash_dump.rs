//! Crash-dump file write (Ctrl+D). Reports the outcome as log lines on the event channel.
use crate::config::ConfigV2;
use crate::events::Event;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

/// `crash/lazyllama_crash_<stamp>.txt` under `storage.data_dir`, else under the state dir
/// (REQ-CFG-008/AC2).
pub fn path(cfg: &ConfigV2, env: &dyn Fn(&str) -> Option<String>, stamp: &str) -> PathBuf {
    cfg.storage
        .data_dir
        .clone()
        .unwrap_or_else(|| super::presets::state_dir(env))
        .join("crash")
        .join(format!("lazyllama_crash_{stamp}.txt"))
}

/// A new file that only the owner can read, in a directory that only the owner can enter when
/// it has to be made, and its path: `path`, or with a number before the extension when the name
/// is taken. The file is made with `O_EXCL`: nothing is overwritten and no link is followed.
async fn create_private(path: &Path) -> std::io::Result<(tokio::fs::File, PathBuf)> {
    if let Some(dir) = path.parent() {
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .await?;
    }
    let mut name = path.to_path_buf();
    let mut number = 1_u32;
    loop {
        let made = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&name)
            .await;
        match made {
            Ok(file) => return Ok((file, name)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                number = number.checked_add(1).ok_or(e)?;
                name = numbered(path, number);
            }
            Err(e) => return Err(e),
        }
    }
}

/// `dir/name.ext` as `dir/name_<number>.ext`.
fn numbered(path: &Path, number: u32) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()));
    path.with_file_name(format!("{stem}_{number}{}", ext.unwrap_or_default()))
}

/// The dump text with the runtime fingerprint after it (REQ-RT-007/AC1, INV-14): JSON, or the
/// reason when there is none (INV-18). A fingerprint holds no credential: URLs are stripped.
pub fn with_fingerprint(
    mut content: String,
    fingerprint: Result<crate::runtime::fingerprint::Fingerprint, String>,
) -> String {
    content.push_str("\n--- RUNTIME FINGERPRINT ---\n");
    let body =
        fingerprint.and_then(|f| serde_json::to_string_pretty(&f).map_err(|e| e.to_string()));
    match body {
        Ok(json) => content.push_str(&json),
        Err(why) => {
            content.push_str(&serde_json::json!({ "unavailable": why }).to_string());
        }
    }
    content.push('\n');
    content
}

/// Write `content` to a new file at `path` and send the result as an `Event::LogLine`.
pub async fn write_crash_dump(path: String, content: String, tx_d: mpsc::Sender<Event>) {
    let line = match create_private(Path::new(&path)).await {
        Ok((file, made)) => save(file, &made, &content).await,
        Err(e) => format!(">>> CRASH DUMP ERROR: cannot create {path} ({e})"),
    };
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx_d.send(Event::LogLine(line)).await;
}

/// The content into `file`, and the line that says how it ended.
async fn save(mut file: tokio::fs::File, path: &Path, content: &str) -> String {
    use tokio::io::AsyncWriteExt;
    // `tokio::fs::File` buffers: only `flush` says whether the last write reached it
    let written = async {
        file.write_all(content.as_bytes()).await?;
        file.flush().await
    };
    let path = path.display();
    match written.await {
        Ok(()) => format!(">>> CRASH DUMP: saved to {path}"),
        Err(e) => format!(">>> CRASH DUMP ERROR: write failed -> {path} ({e})"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    async fn said(path: &str) -> String {
        let (tx, mut rx) = mpsc::channel(1);
        write_crash_dump(path.to_string(), "dump".to_string(), tx).await;
        match rx.recv().await.unwrap() {
            Event::LogLine(line) => line,
            _ => String::new(),
        }
    }

    /// `/dev/full` opens, and every write to it fails with "no space left".
    #[tokio::test]
    async fn a_dump_that_did_not_reach_the_disk_is_not_reported_as_saved() {
        let full = tokio::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .await
            .unwrap();
        let line = save(full, Path::new("/dev/full"), "dump").await;
        assert!(line.contains("CRASH DUMP ERROR: write failed"), "{line}");
        assert!(line.contains("No space left"), "{line}");
    }

    /// Verifies: REQ-CFG-008/AC2
    #[tokio::test]
    async fn a_dump_whose_directory_cannot_be_made_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("crash"), "a file").unwrap();
        let path = dir.path().join("crash/dump").display().to_string();
        let line = said(&path).await;
        assert!(line.contains("CRASH DUMP ERROR: cannot create"), "{line}");
    }

    #[tokio::test]
    async fn a_saved_dump_holds_its_content_when_it_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dump").display().to_string();
        let line = said(&path).await;
        assert!(line.contains("saved to"), "{line}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "dump");
    }

    /// Verifies: REQ-CFG-008/AC2
    #[tokio::test]
    async fn an_existing_name_is_never_overwritten_and_a_link_is_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "keep").unwrap();
        let path = dir.path().join("dump.txt");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        std::fs::write(dir.path().join("dump_2.txt"), "old").unwrap();
        let line = said(&path.display().to_string()).await;
        let made = dir.path().join("dump_3.txt");
        assert!(
            line.ends_with(&format!("saved to {}", made.display())),
            "{line}"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("dump_2.txt")).unwrap(),
            "old"
        );
        assert_eq!(std::fs::read_to_string(&made).unwrap(), "dump");
        let mode = std::fs::metadata(&made).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
