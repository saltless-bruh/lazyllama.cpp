//! The TUI's only producer besides the key poller: the daemon's event stream, turned back into
//! the `Event` values the panels already understand, so every screen and snapshot stays as it
//! was. Reconnects every `RECONNECT_MS`; never starts anything (REQ-TUI-001/AC2).
use crate::client::{self, Client, ClientError};
use crate::daemon::paths::RuntimePaths;
use crate::daemon::wire::WireEvent;
use crate::events::Event;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;

/// How often an offline TUI tries the daemon again (REQ-TUI-001/AC2: "retry").
pub const RECONNECT_MS: u64 = 1_000;

/// The client the dispatcher uses; `None` while offline.
pub type ClientSlot = Arc<RwLock<Option<Client>>>;

/// The inverse of the daemon hub's mapping. Daemon bookkeeping (state, task) arrives as log
/// lines already, so those carry no extra event.
pub fn to_event(w: WireEvent) -> Option<Event> {
    Some(match w {
        WireEvent::Telemetry(h) => Event::HardwareUpdate {
            ram_used: h.ram_used,
            cpu_load: h.cpu_load,
            gpu: h.gpu,
            cpu_cores: h.cpu_cores,
            swap_used: h.swap_used,
            swap_total: h.swap_total,
            processes: h.processes,
            users: h.users,
            sys_uptime: h.sys_uptime,
        },
        WireEvent::Log { line } => Event::LogLine(line),
        WireEvent::Models { ids } => Event::ModelsFetched(ids),
        WireEvent::PortAudit { text } => Event::PortAudit(text),
        WireEvent::ActiveModel { profile } => {
            profile.map_or(Event::ActiveModelCleared, Event::ActiveModelSet)
        }
        WireEvent::Error { source, message } => Event::Error { source, message },
        WireEvent::Lagged { dropped } => Event::LogLine(format!(
            ">>> EVENTS: {dropped} daemon events skipped (this client fell behind)"
        )),
        WireEvent::State { .. } | WireEvent::Task(_) => return None,
    })
}

/// Attach, follow, and on any loss report `Offline` and try again, for the TUI's lifetime.
pub async fn run(
    paths: Option<RuntimePaths>,
    control_port: u16,
    tx: mpsc::Sender<Event>,
    slot: ClientSlot,
) {
    loop {
        let tried = match client::connect(paths.as_ref(), control_port).await {
            Ok((c, session)) => {
                set(&slot, Some(c.clone()));
                if tx.send(Event::Online(Box::new(session))).await.is_err() {
                    return; // the TUI is gone
                }
                let sink = tx.clone();
                // ignored: an Err only means the stream could not be opened; both cases go OFFLINE
                let _ = c
                    .follow_events(|w| {
                        if let Some(e) = to_event(w) {
                            // ignored: a full UI queue drops this event, like a lagged stream
                            let _ = sink.try_send(e);
                        }
                    })
                    .await;
                set(&slot, None);
                vec![c.endpoint.clone()]
            }
            Err(ClientError::Offline(o)) => o.tried,
            Err(e) => vec![e.to_string()],
        };
        if tx.send(Event::Offline(tried)).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(RECONNECT_MS)).await;
    }
}

fn set(slot: &ClientSlot, c: Option<Client>) {
    *slot.write().unwrap_or_else(|p| p.into_inner()) = c;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::client::events::drain_messages;

    /// Verifies: REQ-TUI-001/AC1
    #[test]
    fn bridge_maps_recorded_sse_to_events() {
        let mut sse = String::from(
            "event: telemetry\ndata: {\"kind\":\"telemetry\",\"ram_used\":12.5,\"cpu_load\":40,\"gpu\":null,\"cpu_cores\":[1.0],\"swap_used\":0.0,\"swap_total\":8.0,\"processes\":[],\"users\":{},\"sys_uptime\":9}\n\n\
             event: log\ndata: {\"kind\":\"log\",\"line\":\">>> hi\"}\n\n\
             event: active_model\ndata: {\"kind\":\"active_model\",\"profile\":\"A\"}\n\n\
             event: state\ndata: {\"kind\":\"state\",\"from\":\"READY\",\"to\":\"MODEL_LOADING\"}\n\n",
        );
        let events: Vec<Event> = drain_messages(&mut sse)
            .into_iter()
            .filter_map(to_event)
            .collect();
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(
            events[0],
            Event::HardwareUpdate {
                cpu_load: 40,
                gpu: None,
                ..
            }
        ));
        assert!(matches!(&events[1], Event::LogLine(l) if l == ">>> hi"));
        assert!(matches!(&events[2], Event::ActiveModelSet(p) if p == "A"));
    }

    /// Verifies: REQ-TUI-001/AC2
    #[tokio::test]
    async fn bridge_says_that_a_daemon_which_accepts_did_not_answer() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path().display().to_string();
        let paths =
            RuntimePaths::from_env(&|k| (k == "XDG_RUNTIME_DIR").then(|| runtime.clone())).unwrap();
        std::fs::create_dir_all(&paths.dir).unwrap();
        let listener = tokio::net::UnixListener::bind(&paths.socket).unwrap();
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((c, _)) = listener.accept().await {
                held.push(c);
            }
        });
        let (tx, mut rx) = mpsc::channel(8);
        let h = tokio::spawn(run(Some(paths), 1, tx, ClientSlot::default()));
        let ev = tokio::time::timeout(Duration::from_secs(60), rx.recv())
            .await
            .unwrap();
        h.abort();
        silent.abort();
        let Some(Event::Offline(tried)) = ev else {
            panic!("expected Offline, got {ev:?}");
        };
        assert!(tried[0].contains("did not answer within 10 s"), "{tried:?}");
    }

    /// Verifies: REQ-TUI-001/AC2
    #[tokio::test]
    async fn bridge_reports_offline_and_keeps_retrying() {
        let (tx, mut rx) = mpsc::channel(8);
        let slot: ClientSlot = Arc::default();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let h = tokio::spawn(run(None, port, tx, slot.clone()));
        for _ in 0..2 {
            let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap();
            match ev {
                Some(Event::Offline(tried)) => {
                    assert_eq!(tried, vec![format!("http://127.0.0.1:{port}")]);
                }
                other => panic!("expected Offline, got {other:?}"),
            }
        }
        assert!(slot.read().unwrap().is_none());
        h.abort();
    }
}
