//! A request that is refused for its size (413), or for want of room for its body (503), is
//! still read to its end before the answer goes out (REQ-PRX-017/AC1). A server that answers and closes with unread data in the socket breaks
//! the client's pipe, or resets the connection, and the answer is lost. hyper drains only what
//! has already arrived when a handler drops a body. Nothing is stored, and both the bytes and
//! the time are bounded.
use super::body_budget::Unread;
use crate::config::{REFUSED_BODY_DRAIN_BYTES, REFUSED_BODY_DRAIN_MS};
use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_stream::{Stream, StreamExt};

/// A request body that comes back here when the handler drops it.
struct Returned {
    body: Option<BodyDataStream>,
    back: Option<oneshot::Sender<BodyDataStream>>,
    /// The client waits for `100 Continue` and was not asked for the body: it sends none, so
    /// there is nothing to read.
    held_back: bool,
}

impl Stream for Returned {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.held_back = false;
        match self.body.as_mut() {
            Some(b) => Pin::new(b).poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

impl Drop for Returned {
    fn drop(&mut self) {
        let body = self.body.take().filter(|_| !self.held_back);
        if let (Some(body), Some(back)) = (body, self.back.take()) {
            // ignored: nobody waits for it once the answer is made
            let _ = back.send(body);
        }
    }
}

/// Read what is left of `body` and throw it away, up to the bounds.
async fn discard(mut body: BodyDataStream) {
    let read = async {
        let mut left = REFUSED_BODY_DRAIN_BYTES;
        while let Some(Ok(data)) = body.next().await {
            let Some(rest) = left.checked_sub(data.len() as u64) else {
                return;
            };
            left = rest;
        }
    };
    // ignored: past the bound the answer goes out and the connection closes, as without this
    let _ = tokio::time::timeout(Duration::from_millis(REFUSED_BODY_DRAIN_MS), read).await;
}

/// Sits inside the authentication layer: a request that fails it is answered as before.
pub(super) async fn middleware(req: Request, next: Next) -> Response {
    let (back, mut returned) = oneshot::channel();
    let held_back = req.headers().contains_key(header::EXPECT);
    let req = req.map(|body| {
        Body::from_stream(Returned {
            body: Some(body.into_data_stream()),
            back: Some(back),
            held_back,
        })
    });
    let answer = next.run(req).await;
    let unread = answer.extensions().get::<Unread>().is_some();
    if (unread || answer.status() == StatusCode::PAYLOAD_TOO_LARGE)
        && let Ok(body) = returned.try_recv()
    {
        discard(body).await;
    }
    answer
}
