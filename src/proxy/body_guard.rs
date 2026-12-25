//! The response body of a proxied request: bytes in, bytes out, and an error (nothing
//! fabricated) when the upstream fails, stalls or a forced runtime switch cancels the request.
use super::inflight::InFlightGuard;
use axum::body::Bytes;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::{Stream, StreamExt};

type Upstream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

/// Ends the downstream body with an error (hyper aborts the connection) the moment the upstream
/// body fails or stalls longer than `idle`: no synthetic `[DONE]`, nothing fabricated
/// (REQ-PRX-011/AC1). The idle time starts again on every chunk (REQ-PRX-010/AC1).
///
/// A task of its own reads the upstream, so that the upstream connection and the in-flight slot
/// are released also when the client stops reading and the body is not polled (REQ-RT-010/AC1).
/// It holds at most one chunk beside the one in the channel: the client's pace is the upstream's.
pub(super) struct AbortOnError {
    chunks: mpsc::Receiver<Bytes>,
    /// The upstream was relayed to its end (or nobody is left to tell). Sent before `chunks`
    /// closes; anything else, a reader that died included, ends the body with an error.
    complete: Option<oneshot::Receiver<()>>,
}

struct Pump {
    upstream: Upstream,
    chunks: mpsc::Sender<Bytes>,
    idle: Duration,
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
            if self.chunks.send(chunk).await.is_err() {
                return Ok(());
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
        in_flight: Option<InFlightGuard>,
    ) -> Self {
        let (tx, chunks) = mpsc::channel(1);
        let (done, complete) = oneshot::channel();
        let request_id = request_id.to_string();
        let pump = Pump {
            upstream,
            chunks: tx,
            idle,
        };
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
            match ended {
                // ignored: a client that went away reads no ending
                Ok(()) => drop(done.send(())),
                Err(kind) => log(format!(
                    "UPSTREAM_STREAM_ABORTED request_id={request_id} {kind}"
                )),
            }
            drop(keep_open);
        });
        Self {
            chunks,
            complete: Some(complete),
        }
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
        AbortOnError::new(upstream, "r", log, Duration::from_secs(5), None)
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
}
