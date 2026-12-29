//! The response body of a proxied request: bytes in, bytes out, and an error (nothing
//! fabricated) when the upstream fails or stalls, the client stops reading, or a forced runtime
//! switch cancels the request.
use super::inflight::InFlightGuard;
use axum::body::Bytes;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_stream::{Stream, StreamExt};

type Upstream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

/// Ends the downstream body with an error (hyper aborts the connection) the moment the upstream
/// body fails or stalls longer than `idle`: no synthetic `[DONE]`, nothing fabricated
/// (REQ-PRX-011/AC1). The idle time starts again on every chunk (REQ-PRX-010/AC1).
///
/// A task of its own reads the upstream, so that a forced switch releases the upstream connection
/// and the in-flight slot also while the body is not polled (REQ-RT-010/AC1). It holds at most
/// one chunk beside the one in the channel: the client's pace is the upstream's. A client that
/// takes no chunk for `stall` is given up in the same way (§6 `proxy.client_stall_ms`).
pub(super) struct AbortOnError {
    chunks: mpsc::Receiver<Bytes>,
    /// The upstream was relayed to its end (or nobody is left to tell). Sent before `chunks`
    /// closes; anything else, a reader that died included, ends the body with an error.
    complete: Option<oneshot::Receiver<()>>,
    cut: ClientCut,
}

/// What an answer and the connection that carries it tell each other.
#[derive(Debug, Default)]
pub(crate) struct ConnectionSignals {
    /// The answer asks for the close: a client that reads nothing never lets the server poll the
    /// body, so an error on the body alone would not reach it.
    pub(crate) cut: Notify,
    /// The client is given up: the close must be a reset.
    pub(crate) reset: AtomicBool,
    /// The socket gave the client up. That drops the body, and the relay must still say why.
    pub(crate) write_stalled: AtomicBool,
}

/// The way from an answer to its connection. It travels as an extension of the response; the
/// server that holds the connection gives its signals to `wire`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClientCut(Arc<OnceLock<Arc<ConnectionSignals>>>);

impl ClientCut {
    pub(crate) fn wire(&self, connection: Arc<ConnectionSignals>) {
        // ignored: an answer goes out on one connection, so it is wired once
        let _ = self.0.set(connection);
    }

    fn cut(&self) {
        if let Some(connection) = self.0.get() {
            connection.reset.store(true, Ordering::SeqCst);
            connection.cut.notify_one();
        }
    }

    fn write_stalled(&self) -> bool {
        self.0
            .get()
            .is_some_and(|c| c.write_stalled.load(Ordering::SeqCst))
    }
}

const CLIENT_STALLED: &str = "client stopped reading";

struct Pump {
    upstream: Upstream,
    chunks: mpsc::Sender<Bytes>,
    idle: Duration,
    stall: Duration,
}

impl Pump {
    /// Relay until the upstream ends or the client goes away (`Ok`), or say why it was aborted.
    async fn relay(mut self) -> Result<(), &'static str> {
        loop {
            let next = tokio::select! {
                _ = self.chunks.closed() => return Ok(()),
                next = tokio::time::timeout(self.idle, self.upstream.next()) => next,
            };
            let chunk = match next {
                Err(_) => return Err("idle timeout between chunks"),
                Ok(Some(Err(_))) => return Err("upstream failed mid-stream"),
                Ok(None) => return Ok(()),
                Ok(Some(Ok(chunk))) => chunk,
            };
            // waits until the client has taken the chunk before this one
            match tokio::time::timeout(self.stall, self.chunks.send(chunk)).await {
                Err(_) => return Err(CLIENT_STALLED),
                Ok(Err(_)) => return Ok(()),
                Ok(Ok(())) => {}
            }
        }
    }
}

impl AbortOnError {
    pub(super) fn new(
        upstream: Upstream,
        request_id: &str,
        log: Box<dyn Fn(String) + Send + Sync>,
        idle: Duration,
        stall: Duration,
        in_flight: Option<InFlightGuard>,
    ) -> Self {
        let (tx, chunks) = mpsc::channel(1);
        let (done, complete) = oneshot::channel();
        let request_id = request_id.to_string();
        let pump = Pump {
            upstream,
            chunks: tx,
            idle,
            stall,
        };
        let cut = ClientCut::default();
        let client = cut.clone();
        tokio::spawn(async move {
            // held until the upstream is done with; a forced switch ends it (REQ-RT-010/AC1)
            let (_guard, cancelled) = match in_flight {
                Some(g) => {
                    let signal = g.cancel_signal();
                    (Some(g), Some(signal))
                }
                None => (None, None),
            };
            let cancelled = async {
                match cancelled {
                    Some(signal) => signal.await,
                    None => std::future::pending().await,
                }
            };
            // the sender outlives the relay, so the reason is set before the channel closes
            let keep_open = pump.chunks.clone();
            let ended = tokio::select! {
                biased;
                _ = cancelled => Err("cancelled by a forced runtime switch"),
                ended = pump.relay() => ended,
            };
            // the socket timer may have been first: the relay then only saw its body dropped
            let ended = match ended {
                Ok(()) if client.write_stalled() => Err(CLIENT_STALLED),
                ended => ended,
            };
            match ended {
                // ignored: a client that went away reads no ending
                Ok(()) => drop(done.send(())),
                Err(kind) => {
                    log(format!(
                        "UPSTREAM_STREAM_ABORTED request_id={request_id} {kind}"
                    ));
                    if kind == CLIENT_STALLED {
                        client.cut();
                    }
                }
            }
            drop(keep_open);
        });
        Self {
            chunks,
            complete: Some(complete),
            cut,
        }
    }

    pub(super) fn cut(&self) -> ClientCut {
        self.cut.clone()
    }
}

impl Stream for AbortOnError {
    type Item = Result<Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.chunks.poll_recv(cx) {
            Poll::Ready(Some(b)) => Poll::Ready(Some(Ok(b))),
            Poll::Ready(None) => match self.complete.take().map(|mut c| c.try_recv()) {
                None | Some(Ok(())) => Poll::Ready(None),
                // The same ending for every cause: an error on the body, nothing fabricated.
                Some(Err(_)) => {
                    Poll::Ready(Some(Err(std::io::Error::other("upstream stream aborted"))))
                }
            },
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // a panic is the fault under test
    use super::*;

    async fn body(upstream: Upstream) -> Vec<Result<Bytes, std::io::Error>> {
        let log = Box::new(|_| ());
        let long = Duration::from_secs(5);
        AbortOnError::new(upstream, "r", log, long, long, None)
            .collect()
            .await
    }

    /// Verifies: REQ-PRX-011/AC1
    ///
    /// The reading task ends without having seen the upstream end: the body must not look
    /// complete (INV-01).
    #[tokio::test]
    async fn a_reader_that_dies_ends_the_body_with_an_error() {
        let chunks = tokio_stream::iter([1, 2]).map(|n| {
            assert_ne!(n, 2, "injected fault");
            Ok(Bytes::from_static(b"one"))
        });
        let got = body(Box::pin(chunks)).await;
        assert!(got.last().unwrap().is_err(), "{got:?}");
    }

    /// Verifies: REQ-PRX-002/AC1
    #[tokio::test]
    async fn a_finished_upstream_ends_the_body_cleanly() {
        let got = body(Box::pin(tokio_stream::iter([Ok(Bytes::from_static(
            b"all",
        ))])))
        .await;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].as_ref().unwrap().as_ref(), b"all");
    }

    const STALL: Duration = Duration::from_secs(300);

    /// Says when it is dropped, as the upstream connection is.
    struct Held(Upstream, Option<oneshot::Sender<()>>);
    impl Stream for Held {
        type Item = reqwest::Result<Bytes>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.0.as_mut().poll_next(cx)
        }
    }
    impl Drop for Held {
        fn drop(&mut self) {
            if let Some(tx) = self.1.take() {
                // ignored: the test ended without asking
                let _ = tx.send(());
            }
        }
    }

    fn endless() -> Upstream {
        Box::pin(tokio_stream::iter(std::iter::repeat_with(|| {
            Ok(Bytes::from_static(b"more"))
        })))
    }

    /// The body is never polled. After the stall time the slot and the upstream are free, the
    /// log says why, the connection is asked to close and the body ends with an error.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_takes_nothing_is_given_up() {
        let flight = super::super::InFlight::new();
        let (dropped, upstream_gone) = oneshot::channel();
        let (lines, mut log) = mpsc::unbounded_channel();
        let body = AbortOnError::new(
            Box::pin(Held(endless(), Some(dropped))),
            "r",
            Box::new(move |l| drop(lines.send(l))),
            Duration::from_secs(5),
            STALL,
            Some(flight.enter()),
        );
        let connection = Arc::new(ConnectionSignals::default());
        body.cut().wire(connection.clone());
        let began = tokio::time::Instant::now();
        tokio::time::timeout(2 * STALL, flight.wait_idle())
            .await
            .expect("the slot is still held");
        assert!(began.elapsed() >= STALL, "{:?}", began.elapsed());
        upstream_gone.await.unwrap();
        assert_eq!(
            log.recv().await.unwrap(),
            "UPSTREAM_STREAM_ABORTED request_id=r client stopped reading"
        );
        connection.cut.notified().await;
        let rest: Vec<_> = body.collect().await;
        assert!(rest.last().unwrap().is_err(), "{rest:?}");
    }

    /// The time starts again on each chunk that the client takes.
    #[tokio::test(start_paused = true)]
    async fn a_slow_client_that_takes_data_is_not_given_up() {
        let chunks = tokio_stream::iter((0..5).map(|_| Ok(Bytes::from_static(b"one"))));
        let long = Duration::from_secs(5);
        let log = Box::new(|_| ());
        let mut body = AbortOnError::new(Box::pin(chunks), "r", log, long, STALL, None);
        let mut got = 0;
        loop {
            tokio::time::sleep(STALL - Duration::from_secs(1)).await;
            let Some(chunk) = body.next().await else {
                break;
            };
            chunk.unwrap();
            got += 1;
        }
        assert_eq!(got, 5);
    }
}
