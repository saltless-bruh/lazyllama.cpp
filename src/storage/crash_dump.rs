//! Crash-dump file write (Ctrl+D). Reports the outcome as log lines on the event channel.
use crate::events::Event;
use tokio::sync::mpsc;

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
    match tokio::fs::File::create(&path).await {
        Ok(mut file) => {
            if file.write_all(content.as_bytes()).await.is_ok() {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_d
                    .send(Event::LogLine(format!(">>> CRASH DUMP: saved to {}", path)))
                    .await;
            } else {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx_d
                    .send(Event::LogLine(format!(
                        ">>> CRASH DUMP ERROR: write failed -> {}",
                        path
                    )))
                    .await;
            }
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
