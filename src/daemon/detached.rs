//! An operator's change outlives the client that asked for it: a disconnect drops the wait for
//! the answer, never the change, so nothing is left half done and no lock is released early.
use crate::error::{ApiError, ErrorCode};
use axum::response::{IntoResponse, Response};

/// Answer with `work`, run in a task of its own. It runs to its end also when this future is
/// dropped.
pub(super) async fn to_the_end(work: impl Future<Output = Response> + Send + 'static) -> Response {
    tokio::spawn(work).await.unwrap_or_else(|e| {
        ApiError::new(ErrorCode::Internal, format!("the change ended early: {e}")).into_response()
    })
}
