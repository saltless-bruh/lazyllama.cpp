//! The operator's stops, counted, and the mark that a client takes from a preview or from a
//! screen and gives back with its change (CR-24): a stop in between refuses the change.
use super::instances::Instances;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

/// What a refused change says.
pub const STOPPED_MEANWHILE: &str = "the runtime was stopped in the meantime; nothing was changed";

pub(super) struct Stops {
    /// Names this daemon run, so that a restarted daemon gives no equal mark.
    run: String,
    /// A switch that was waiting when a stop happens is cancelled.
    count: watch::Sender<u64>,
    /// Held while a mark is compared and the count changes.
    gate: Mutex<()>,
}

impl Stops {
    pub(super) fn new() -> Stops {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let nanos = since.map_or(0, |d| d.as_nanos());
        Stops {
            run: format!("{nanos:x}.{:x}", std::process::id()),
            count: watch::channel(0).0,
            gate: Mutex::new(()),
        }
    }
}

impl Instances {
    /// Fires at the next operator stop.
    pub(crate) fn stop_signal(&self) -> watch::Receiver<u64> {
        self.stops.count.subscribe()
    }

    /// The mark of now. A client treats it as opaque.
    pub fn stop_mark(&self) -> String {
        format!("{}-{}", self.stops.run, *self.stops.count.borrow())
    }

    /// Whether no stop came since `mark` was given; a client that gives none is not asked.
    /// The caller has its stop signal already, so that no stop falls between the two.
    pub(crate) fn unstopped_since(&self, mark: Option<&str>) -> bool {
        mark.is_none_or(|m| m == self.stop_mark())
    }

    /// The operator stops the runtime: every pending switch gives up.
    pub fn cancel_switches(&self) {
        // ignored: without a mark there is nothing to refuse, and no signal is wanted
        let _ = self.cancel_switches_since(None);
    }

    /// `cancel_switches` unless a stop came since `mark`, then nothing changes. The signal
    /// fires at the stops after this one.
    pub(super) fn cancel_switches_since(&self, mark: Option<&str>) -> Option<watch::Receiver<u64>> {
        let _gate = self.stops.gate.lock().unwrap_or_else(|p| p.into_inner());
        if !self.unstopped_since(mark) {
            return None;
        }
        // the wait ends before the signal: a request that sees the signal sees no wait. And
        // once more after it, for a wait that was set up in between
        self.end_wait();
        self.stops.count.send_modify(|n| *n += 1);
        self.end_wait();
        Some(self.stop_signal())
    }

    /// Whether the main runtime does not run and nothing is about to change that: a start, a
    /// switch and a validation hold the tree for as long as they take.
    pub(crate) async fn is_down(&self) -> bool {
        let Ok(_tree) = self.tree.try_lock() else {
            return false;
        };
        !self.main_runs().await
    }
}
