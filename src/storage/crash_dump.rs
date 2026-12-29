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
/// it has to be made.
async fn create_private(path: &Path) -> std::io::Result<tokio::fs::File> {
    if let Some(dir) = path.parent() {
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .await?;
    }
    tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .await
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

/// Write `content` to `path` and send the result as an `Event::LogLine`.
pub async fn write_crash_dump(path: String, content: String, tx_d: mpsc::Sender<Event>) {
    use tokio::io::AsyncWriteExt;
    match create_private(Path::new(&path)).await {
        Ok(mut file) => {
            // `tokio::fs::File` buffers: only `flush` says whether the last write reached it
            let written = async {
                file.write_all(content.as_bytes()).await?;
                file.flush().await
            };
            let line = match written.await {
                Ok(()) => format!(">>> CRASH DUMP: saved to {}", path),
                Err(e) => format!(">>> CRASH DUMP ERROR: write failed -> {} ({})", path, e),
            };
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_d.send(Event::LogLine(line)).await;
        }
        Err(e) => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_d
                .send(Event::LogLine(format!(
                    ">>> CRASH DUMP ERROR: cannot create {} ({})",
                    path, e
                )))
                .await;
        }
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
        let line = said("/dev/full").await;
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
}
