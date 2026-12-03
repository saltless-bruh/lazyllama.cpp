//! Keyboard input stream: polls the terminal and forwards key presses as `Event::Key`.
use crate::events::Event;
use crossterm::event::{self, Event as CEvent};
use std::time::Duration;
use tokio::sync::mpsc;

/// Task A: Keyboard Input Stream. `event::poll`/`event::read` block, so this runs on a dedicated
/// OS thread (REQ-ARCH-006/AC1) and stops when the event channel closes.
pub fn spawn_key_poller(tx_keys: mpsc::Sender<Event>) {
    let spawned = std::thread::Builder::new()
        .name("key-poller".into())
        .spawn(move || {
            loop {
                match event::poll(Duration::from_millis(250)) {
                    Ok(true) => match event::read() {
                        Ok(CEvent::Key(key)) => {
                            if tx_keys.blocking_send(Event::Key(key)).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                            let _ = tx_keys.blocking_send(Event::Error {
                                source: "keys".into(),
                                message: format!("terminal read failed: {e}"),
                            });
                            break;
                        }
                    },
                    Ok(false) => {
                        if tx_keys.is_closed() {
                            break;
                        }
                    }
                    Err(e) => {
                        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                        let _ = tx_keys.blocking_send(Event::Error {
                            source: "keys".into(),
                            message: format!("terminal poll failed: {e}"),
                        });
                        break;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        // The terminal cannot be read without this thread; say so rather than run deaf.
        eprintln!("saltnitor: cannot start key poller thread: {e}");
    }
}
