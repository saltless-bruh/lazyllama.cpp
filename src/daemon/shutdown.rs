//! SIGTERM/SIGINT (REQ-DMN-009, REQ-PRX-012): stop accepting, let in-flight requests finish for
//! up to `shutdown_grace_ms`, then stop the managed runtime, remove the socket and the token.
//! Whatever is still in flight after the grace period ends with the process.
use super::paths::RuntimePaths;
use super::server::Shared;
use crate::config::SHUTDOWN_GRACE_MS;
use crate::runtime::{Mode, Runtime};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// The listeners being served: `stop` ends accepting; each server sends on `done` when its last
/// connection has closed.
pub struct Served {
    pub stop: watch::Sender<bool>,
    pub done: mpsc::Receiver<()>,
    pub servers: usize,
}

/// A future for `with_graceful_shutdown`: resolves when `stop` is set.
pub async fn stopped(mut rx: watch::Receiver<bool>) {
    // ignored: Err means the sender is gone, which also means stop
    let _ = rx.wait_for(|s| *s).await;
}

/// Wait for SIGTERM or SIGINT.
pub async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(mut term), Ok(mut int)) => {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        _ => std::future::pending::<()>().await,
    }
}

pub async fn drain_and_stop(
    mut s: Served,
    rt: &Arc<Runtime>,
    shared: &Shared,
    paths: &RuntimePaths,
) {
    shared.stopping.store(true, Ordering::SeqCst);
    shared.log("lazyllama: daemon stopping: no new connections; draining".to_string());
    s.stop.send_replace(true);
    let grace = Duration::from_millis(SHUTDOWN_GRACE_MS);
    let drained = tokio::time::timeout(grace, async {
        for _ in 0..s.servers {
            if s.done.recv().await.is_none() {
                break;
            }
        }
    })
    .await;
    if drained.is_err() {
        shared.log(format!(
            "lazyllama: requests still in flight after {SHUTDOWN_GRACE_MS} ms are aborted"
        ));
    }
    // at the same time, so that a runtime that ignores SIGTERM costs one grace period, not two
    let main = async {
        if matches!(rt.mode, Mode::Managed { .. })
            && let Err(e) = rt.stop().await
        {
            shared.log(format!("lazyllama: {e}"));
        }
    };
    let ((), stuck) = tokio::join!(main, shared.helpers.stop_all());
    for (id, pid) in stuck {
        shared.log(format!(
            "lazyllama: the process tree of helper {id} (pid {pid}) did not stop"
        ));
    }
    // after the stop, which cancels the waits: what is left is a config write or a step that ends
    let changes = tokio::time::timeout(grace, shared.changes.done()).await;
    if changes.is_err() {
        shared.log(format!(
            "lazyllama: a change still under way after {SHUTDOWN_GRACE_MS} ms is aborted"
        ));
    }
    for f in [&paths.socket, &paths.token, &paths.dir.join("runtime.key")] {
        // ignored: the file may already be gone; nothing else can be done at exit
        let _ = std::fs::remove_file(f);
    }
    shared.log("lazyllama: daemon stopped".to_string());
}
