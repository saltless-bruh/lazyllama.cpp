//! An operator's change outlives the client that asked for it: a disconnect drops the wait for
//! the answer, never the change, so nothing is left half done and no lock is released early.
use crate::error::{ApiError, ErrorCode};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use tokio::sync::watch;

use super::server::Shared;

/// Answer with `work`, run in a task of its own. It runs to its end also when this future is
/// dropped, and a shutdown waits for it.
pub(super) async fn to_the_end(
    shared: Arc<Shared>,
    work: impl Future<Output = Response> + Send + 'static,
) -> Response {
    let change = shared.changes.begin();
    let task = tokio::spawn(async move {
        let _change = change;
        work.await
    });
    task.await.unwrap_or_else(|e| {
        let why = format!("the change ended early: {e}");
        shared.log(format!("daemon: {why}"));
        ApiError::new(ErrorCode::Internal, why).into_response()
    })
}

/// The changes under way that no client may be waiting for. A shutdown waits for them.
#[derive(Default)]
pub struct Changes(watch::Sender<usize>);

/// One change under way, until it is dropped.
pub struct Change(watch::Sender<usize>);

impl Changes {
    pub fn begin(&self) -> Change {
        self.0.send_modify(|n| *n += 1);
        Change(self.0.clone())
    }

    /// Returns when no change is under way.
    pub async fn done(&self) {
        // ignored: the sender is `self`, so the channel cannot be closed
        let _ = self.0.subscribe().wait_for(|n| *n == 0).await;
    }
}

impl Drop for Change {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}
