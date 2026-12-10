//! `GET /admin/events` (REQ-DMN-004): one broadcast receiver per client. A client that falls
//! behind loses events and is told how many (`lagged`); the daemon never waits for it.
use super::wire::WireEvent;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use std::convert::Infallible;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::{Stream, StreamExt};

/// The daemon's events as seen by one client: `Lagged(n)` becomes `WireEvent::Lagged`.
pub fn wire_stream(rx: broadcast::Receiver<WireEvent>) -> impl Stream<Item = WireEvent> {
    BroadcastStream::new(rx).map(|r| match r {
        Ok(w) => w,
        Err(BroadcastStreamRecvError::Lagged(n)) => WireEvent::Lagged { dropped: n },
    })
}

/// One SSE message per event: `event: <kind>`, `data: <json>`. The stream ends at the first
/// event after `stopping()` turns true, so an attached client never holds a shutdown drain.
pub fn sse(
    rx: broadcast::Receiver<WireEvent>,
    stopping: impl Fn() -> bool + Send + 'static,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let s = wire_stream(rx).take_while(move |_| !stopping()).map(|w| {
        let ev = SseEvent::default().event(w.kind());
        Ok(ev
            .json_data(&w)
            .unwrap_or_else(|_| SseEvent::default().event("error")))
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// Verifies: REQ-DMN-004/AC2
    #[tokio::test]
    async fn lagged_receiver_yields_lagged_then_continues() {
        let (tx, rx) = broadcast::channel(4);
        for i in 0..14 {
            tx.send(WireEvent::Log {
                line: i.to_string(),
            })
            .unwrap();
        }
        let mut s = Box::pin(wire_stream(rx));
        assert_eq!(s.next().await, Some(WireEvent::Lagged { dropped: 10 }));
        assert_eq!(s.next().await, Some(WireEvent::Log { line: "10".into() }));
        drop(tx);
        let rest: Vec<_> = s.collect().await;
        assert_eq!(rest.len(), 3);
    }
}
