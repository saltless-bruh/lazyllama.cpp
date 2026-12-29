//! The in-flight counter: how many main-runtime requests are streaming right now, and how many
//! wait behind the ensure lock (REQ-RT-010/AC1, REQ-TUI-013). It is the interim drain rule until
//! the P6 leases. A runtime switch waits for `active() == 0`, or cancels the streams (force).
//!
//! Only a request that goes to the main runtime holds a guard. A helper request (embeddings,
//! rerank) never takes one: a switch never waits for it and never cancels it.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Notify, watch};

/// Active and queued request counts at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct RequestCounts {
    pub active: usize,
    pub queued: usize,
}

#[derive(Debug)]
pub struct InFlight {
    active: AtomicUsize,
    queued: AtomicUsize,
    idle: Notify,
    /// Bumped by `cancel_all`; a guard that entered earlier sees the change.
    cancel: watch::Sender<u64>,
    counts: watch::Sender<RequestCounts>,
}

impl InFlight {
    pub fn new() -> Arc<InFlight> {
        Arc::new(InFlight {
            active: AtomicUsize::new(0),
            queued: AtomicUsize::new(0),
            idle: Notify::new(),
            cancel: watch::channel(0).0,
            counts: watch::channel(RequestCounts::default()).0,
        })
    }

    /// A request is streaming from the main runtime until the guard is dropped.
    pub fn enter(self: &Arc<Self>) -> InFlightGuard {
        self.active.fetch_add(1, Ordering::SeqCst);
        self.publish();
        InFlightGuard {
            flight: self.clone(),
            cancelled: self.cancel.subscribe(),
        }
    }

    /// A request waits behind the ensure lock until the guard is dropped.
    pub fn queue(self: &Arc<Self>) -> QueuedGuard {
        self.queued.fetch_add(1, Ordering::SeqCst);
        self.publish();
        QueuedGuard(self.clone())
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }

    pub fn counts(&self) -> RequestCounts {
        RequestCounts {
            active: self.active(),
            queued: self.queued(),
        }
    }

    /// Counts now and on every change (the admin event stream follows it).
    pub fn watch_counts(&self) -> watch::Receiver<RequestCounts> {
        self.counts.subscribe()
    }

    /// Ask every request that holds a guard now to end. Returns how many there were.
    pub fn cancel_all(&self) -> usize {
        let n = self.active();
        self.cancel.send_modify(|g| *g += 1);
        n
    }

    /// Wait until no request holds a guard. There is no timeout: the caller decides.
    pub async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            // Register before the check, so a drop between the check and the wait is not lost.
            notified.as_mut().enable();
            if self.active() == 0 {
                return;
            }
            notified.await;
        }
    }

    fn publish(&self) {
        self.counts.send_replace(self.counts());
    }
}

/// Held for the whole stream of one main-runtime request.
#[derive(Debug)]
pub struct InFlightGuard {
    flight: Arc<InFlight>,
    cancelled: watch::Receiver<u64>,
}

impl InFlightGuard {
    /// A future that resolves when a forced switch cancels the streams that entered before it.
    /// It owns its own receiver, so the caller can keep it across polls.
    pub fn cancel_signal(&self) -> Cancelled {
        let mut rx = self.cancelled.clone();
        Box::pin(async move {
            // An error means the counter is gone: nothing can cancel this request any more.
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// See `InFlightGuard::cancel_signal`.
pub type Cancelled = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.flight.active.fetch_sub(1, Ordering::SeqCst);
        self.flight.publish();
        self.flight.idle.notify_waiters();
    }
}

/// Held while a request waits for the ensure lock.
#[derive(Debug)]
pub struct QueuedGuard(Arc<InFlight>);

impl Drop for QueuedGuard {
    fn drop(&mut self) {
        self.0.queued.fetch_sub(1, Ordering::SeqCst);
        self.0.publish();
    }
}
