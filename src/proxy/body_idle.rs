//! A request body that stops arriving (§6 `listener.request_body_idle_ms`, CR-21). Every route's
//! body passes here, on TCP and on the Unix socket, so one limit covers all that is read. There
//! is no limit on the whole time of an upload.
use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::time::Sleep;
use tokio_stream::Stream;

use super::streaming::RequestId;
use crate::error::{ApiError, ErrorCode};

/// A body that fails when its reader waits `idle` for the next data. Only a reader that waits
/// is timed: the time starts when a poll finds nothing and ends with the next piece.
struct Idle {
    body: BodyDataStream,
    idle: Duration,
    waiting: Option<Pin<Box<Sleep>>>,
    stopped: Arc<AtomicBool>,
}

impl Stream for Idle {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Poll::Ready(next) = Pin::new(&mut self.body).poll_next(cx) {
            self.waiting = None;
            return Poll::Ready(next);
        }
        let idle = self.idle;
        let waiting = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)));
        if waiting.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.stopped.store(true, Ordering::SeqCst);
        let why = std::io::Error::from(std::io::ErrorKind::TimedOut);
        Poll::Ready(Some(Err(axum::Error::new(why))))
    }
}

/// Whatever the reader made of the failed body, the answer says what happened, and the
/// connection closes: what is left of the body will not be read.
pub(super) async fn middleware(State(idle): State<Duration>, req: Request, next: Next) -> Response {
    let request_id = req.extensions().get::<RequestId>().cloned();
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    let req = req.map(|body| {
        Body::from_stream(Idle {
            body: body.into_data_stream(),
            idle,
            waiting: None,
            stopped: flag,
        })
    });
    let answer = next.run(req).await;
    if !stopped.load(Ordering::SeqCst) {
        return answer;
    }
    let mut error = ApiError::new(
        ErrorCode::RequestInvalid,
        format!(
            "the request body stopped arriving: no data for {} ms",
            idle.as_millis()
        ),
    );
    if let Some(RequestId(id)) = request_id {
        error = error.request_id(id);
    }
    let mut answer = error.into_response();
    answer
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    answer
}
