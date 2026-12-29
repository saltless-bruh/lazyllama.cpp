//! Request bodies in memory: each is read under `max_body_bytes` (REQ-PRX-017/AC1) and, all
//! requests together, under one budget (§6 `proxy.max_buffered_bytes`, CR-20). A body stays
//! counted for as long as anything holds its bytes.
use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio_stream::StreamExt;

use crate::error::{ApiError, ErrorCode};

/// The bytes of request bodies that the daemon holds now, and how many it may hold.
pub(super) struct BodyBudget {
    limit: u64,
    used: AtomicU64,
}

/// What one body has taken of the budget; dropping it gives that back.
struct Taken {
    budget: Arc<BodyBudget>,
    bytes: u64,
}

impl Taken {
    /// False: there is no room, and nothing more was taken.
    fn grow(&mut self, more: usize) -> bool {
        let more = more as u64;
        let limit = self.budget.limit;
        let add = |used: u64| used.checked_add(more).filter(|n| *n <= limit);
        let grown = self
            .budget
            .used
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, add)
            .is_ok();
        if grown {
            self.bytes += more;
        }
        grown
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// The bytes of a body together with their count: `Bytes::from_owner` keeps both until the last
/// view of the body is gone, wherever it went.
struct Counted {
    bytes: Vec<u8>,
    _taken: Taken,
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Why a body was not read.
#[derive(Debug)]
pub(super) enum Refused {
    /// Above `max_body_bytes`.
    TooLarge(ApiError),
    /// It could not be read: it is malformed, or the connection failed.
    Unreadable(ApiError),
    /// The budget is used up.
    NoRoom(ApiError),
}

/// The innermost cause says what was wrong; the errors around it only say that a body failed.
fn unreadable(error: &axum::Error) -> Refused {
    let mut cause: &dyn std::error::Error = error;
    while let Some(inner) = cause.source() {
        cause = inner;
    }
    Refused::Unreadable(ApiError::new(
        ErrorCode::RequestInvalid,
        format!("the request body could not be read: {cause}"),
    ))
}

/// Marks an answer that was made before the body was read to its end (see `refused_body`).
#[derive(Clone, Copy)]
pub(super) struct Unread;

impl Refused {
    pub(super) fn answer(self, request_id: &str) -> Response {
        match self {
            Refused::TooLarge(e) | Refused::Unreadable(e) => {
                e.request_id(request_id).into_response()
            }
            Refused::NoRoom(e) => {
                let mut answer = e.request_id(request_id).into_response();
                answer.extensions_mut().insert(Unread);
                answer
            }
        }
    }
}

impl BodyBudget {
    pub(super) fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    pub(super) fn limit(&self) -> u64 {
        self.limit
    }

    #[cfg(test)]
    pub(super) fn used(&self) -> u64 {
        self.used.load(Ordering::SeqCst)
    }

    /// Read a body of at most `max` bytes. A declared `Content-Length` above that is refused
    /// before anything is read. The budget is taken as the bytes arrive, never from the
    /// declaration: a client that declares much and sends little takes little.
    pub(super) async fn read(
        self: &Arc<Self>,
        body: Body,
        content_length: Option<u64>,
        max: u64,
    ) -> Result<Bytes, Refused> {
        let too_large = || {
            Refused::TooLarge(ApiError::new(
                ErrorCode::PayloadTooLarge,
                format!("request body exceeds max_body_bytes ({max})"),
            ))
        };
        if content_length.is_some_and(|n| n > max) {
            return Err(too_large());
        }
        let mut taken = Taken {
            budget: self.clone(),
            bytes: 0,
        };
        let mut read = Vec::new();
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|e| unreadable(&e))?;
            if (read.len() as u64).saturating_add(chunk.len() as u64) > max {
                return Err(too_large());
            }
            if !taken.grow(chunk.len()) {
                let limit = self.limit;
                return Err(Refused::NoRoom(ApiError::new(
                    ErrorCode::ModelBusy,
                    format!(
                        "no room for the request body: the daemon holds at most {limit} bytes of \
                         request bodies at once"
                    ),
                )));
            }
            read.extend_from_slice(&chunk);
        }
        // the slack of a grown buffer is not counted, so it is not kept
        read.shrink_to_fit();
        Ok(Bytes::from_owner(Counted {
            bytes: read,
            _taken: taken,
        }))
    }
}
