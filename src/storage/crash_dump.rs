//! Crash-dump file write (Ctrl+D). Reports the outcome as log lines on the event channel.
use crate::events::Event;
use tokio::sync::mpsc;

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
