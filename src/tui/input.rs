//! Keyboard input stream: polls the terminal and forwards key presses as `Event::Key`.
use crate::events::Event;
use crossterm::event::{self, Event as CEvent};
use std::time::Duration;
use tokio::sync::mpsc;

/// Task A: Keyboard Input Stream.
pub fn spawn_key_poller(tx_keys: mpsc::Sender<Event>) {
    tokio::spawn(async move {
        loop {
            match event::poll(Duration::from_millis(250)) {
                Ok(true) => match event::read() {
                    Ok(CEvent::Key(key)) => {
                        if tx_keys.send(Event::Key(key)).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                        let _ = tx_keys
                            .send(Event::Error {
                                source: "keys".into(),
                                message: format!("terminal read failed: {e}"),
                            })
                            .await;
                        break;
                    }
                },
                Ok(false) => {}
                Err(e) => {
                    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                    let _ = tx_keys
                        .send(Event::Error {
                            source: "keys".into(),
                            message: format!("terminal poll failed: {e}"),
                        })
                        .await;
                    break;
                }
            }
        }
    });
}
