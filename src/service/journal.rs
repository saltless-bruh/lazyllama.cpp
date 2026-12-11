//! `journalctl -u <service> -f` streamed into the event channel (moved from `main.rs`).
use crate::events::Event;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Follow the unit's journal; each line becomes `Event::LogLine`, failures `Event::Error`.
pub fn spawn_journal_follower(
    tx: mpsc::Sender<Event>,
    service: String,
    scope: super::systemd::Scope,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Stream the dynamic service logs asynchronously
        let mut child = match Command::new("journalctl")
            .args(super::systemd::journal_args(scope, &service))
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx
                    .send(Event::Error {
                        source: "journal".into(),
                        message: format!("cannot spawn journalctl: {e}"),
                    })
                    .await;
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx
                .send(Event::Error {
                    source: "journal".into(),
                    message: "cannot capture journalctl stdout".into(),
                })
                .await;
            return;
        };
        let mut reader = BufReader::new(stdout).lines();

        while let Ok(Some(line)) = reader.next_line().await {
            if tx.send(Event::LogLine(line)).await.is_err() {
                break;
            }
        }
    })
}
