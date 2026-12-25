//! The response body of a proxied request: bytes in, bytes out, and an error (nothing
//! fabricated) when the upstream fails, stalls or a forced runtime switch cancels the request.
use super::inflight::InFlightGuard;
use axum::body::Bytes;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio_stream::Stream;

/// Ends the downstream body with an error (hyper aborts the connection) the moment the upstream
/// body fails or stalls longer than `idle`: no synthetic `[DONE]`, nothing fabricated
/// (REQ-PRX-011/AC1). The idle deadline is re-armed on every chunk (REQ-PRX-010/AC1).
pub(super) struct AbortOnError {
    inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
    request_id: String,
    log: Box<dyn Fn(String) + Send + Sync>,
    idle: Duration,
    deadline: Pin<Box<tokio::time::Sleep>>,
    failed: bool,
    /// Counts this request as streaming until the body is dropped, and ends it when a forced
    /// runtime switch cancels the streams (REQ-RT-010/AC1).
    in_flight: Option<(InFlightGuard, super::inflight::Cancelled)>,
}
impl AbortOnError {
    pub(super) fn new(
        inner: Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>,
        request_id: &str,
        log: Box<dyn Fn(String) + Send + Sync>,
        idle: Duration,
        in_flight: Option<InFlightGuard>,
    ) -> Self {
        Self {
            inner,
            request_id: request_id.to_string(),
            log,
            idle,
            deadline: Box::pin(tokio::time::sleep(idle)),
            failed: false,
            in_flight: in_flight.map(|g| {
                let signal = g.cancel_signal();
                (g, signal)
            }),
        }
    }
    fn rearm(&mut self) {
        let now = tokio::time::Instant::now();
        // An absurdly large configured idle must not overflow the clock: treat it as "never".
        let at = now
            .checked_add(self.idle)
            .unwrap_or_else(|| now + Duration::from_secs(86_400 * 365));
        self.deadline.as_mut().reset(at);
    }
    fn abort(&mut self, kind: &str) -> Poll<Option<Result<Bytes, std::io::Error>>> {
        self.failed = true;
        (self.log)(format!(
            "UPSTREAM_STREAM_ABORTED request_id={} {kind}",
            self.request_id
        ));
        Poll::Ready(Some(Err(std::io::Error::other("upstream stream aborted"))))
    }
}
impl Stream for AbortOnError {
    type Item = Result<Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.failed {
            return Poll::Ready(None);
        }
        if let Some((_, signal)) = self.in_flight.as_mut()
            && signal.as_mut().poll(cx).is_ready()
        {
            // The same ending as a failed upstream: an error on the body, nothing fabricated.
            return self.abort("cancelled by a forced runtime switch");
        }
        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(b))) => {
                self.rearm();
                Poll::Ready(Some(Ok(b)))
            }
            Poll::Ready(Some(Err(_))) => self.abort("upstream failed mid-stream"),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if self.deadline.as_mut().poll(cx).is_ready() {
                    self.abort("idle timeout between chunks")
                } else {
                    Poll::Pending
                }
            }
        }
    }
}
