//! A disk write with fsync, away from the async workers.
use std::io;
use std::sync::mpsc;

/// Waits, when it is dropped, until the write has ended: its end of the channel is closed then.
struct Ended(mpsc::Receiver<()>);

impl Drop for Ended {
    fn drop(&mut self) {
        // ignored: nothing is ever sent; `Err` is the news that the write has ended
        let _ = self.0.recv();
    }
}

/// Run `write` on a blocking thread. The callers hold locks of the runtime or of the config, so
/// this future does not let go before the write has ended: awaited, or dropped by a caller that
/// gives up. Only such a drop blocks its thread, for the rest of one small write.
pub async fn off_worker<T: Send + 'static>(
    write: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (writing, ended) = mpsc::channel::<()>();
    let _ended = Ended(ended);
    let task = tokio::task::spawn_blocking(move || {
        let _writing = writing; // closed when the write returns, panics or never runs
        write()
    });
    task.await
        .unwrap_or_else(|e| Err(io::Error::other(format!("the write task failed: {e}"))))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    /// A caller gives up (an operator stop, a client that left) while the write runs. What it
    /// holds is released only after this returns, so the write must have ended by then.
    #[tokio::test]
    async fn a_dropped_wait_still_ends_after_the_write() {
        let (started, has_started) = tokio::sync::oneshot::channel();
        let (release, gate) = mpsc::channel::<()>();
        let written = Arc::new(AtomicBool::new(false));
        let flag = written.clone();
        let mut wait = Box::pin(off_worker(move || {
            // ignored: the test is over when nobody listens
            let _ = started.send(());
            let _ = gate.recv();
            flag.store(true, Ordering::SeqCst);
            Ok(())
        }));
        tokio::select! {
            biased;
            _ = &mut wait => unreachable!("the write is held at its gate"),
            running = has_started => running.unwrap(),
        }
        let releaser = std::thread::spawn(move || {
            // long after a drop that does not wait has returned
            std::thread::sleep(Duration::from_millis(200));
            release.send(()).unwrap();
        });
        drop(wait);
        assert!(written.load(Ordering::SeqCst), "the write still runs");
        releaser.join().unwrap();
    }
}
