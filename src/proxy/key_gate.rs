//! When a wait that sends the upstream key may send it (REQ-SEC-009), and when it has to end.
//! The key goes to the runtime only while that is `Up`. A runtime that lives but is not shown to
//! be `Up` is sent nothing, and the wait stays: what it was asked to load, it goes on loading
//! (DEC-03). The wait ends with the instance it began on.

use tokio::sync::watch;

use super::UpstreamState;

const GONE: &str = "the runtime is not running";

/// The gate of one wait, for one runtime instance. The default is an external runtime's, whose
/// state is not followed: always open.
#[derive(Clone, Default)]
pub struct KeyGate {
    ready: Option<watch::Receiver<UpstreamState>>,
    /// Changes when the instance that the gate was made for has ended.
    ended: Option<watch::Receiver<u64>>,
    /// The guard of that instance, when it is known: a load looks at its process tree.
    guard: Option<u32>,
}

impl KeyGate {
    /// `ready`: the managed runtime's state. `ended`: counts the instances that have ended; from
    /// now on a change means this wait's instance is gone, also when a new one already starts.
    pub fn new(
        ready: Option<watch::Receiver<UpstreamState>>,
        mut ended: Option<watch::Receiver<u64>>,
    ) -> Self {
        if let Some(rx) = &mut ended {
            rx.mark_unchanged();
        }
        KeyGate {
            ready,
            ended,
            guard: None,
        }
    }

    /// The gate of the instance whose recorded PID is `guard`. Take the PID after the gate was
    /// made: a PID of a newer instance then comes with a gate that is already closed.
    pub fn guarded_by(mut self, guard: Option<u32>) -> Self {
        self.guard = guard;
        self
    }

    pub fn guard_pid(&self) -> Option<u32> {
        self.guard
    }

    /// Returns when a request with the key may be sent now. `Err`: the instance is gone.
    pub async fn open(&self) -> Result<(), String> {
        let Some(ready) = &self.ready else {
            return Ok(());
        };
        let mut ready = ready.clone();
        tokio::select! {
            biased;
            () = self.gone() => Err(GONE.into()),
            up = ready.wait_for(|s| *s == UpstreamState::Up) => {
                up.map(drop).map_err(|_| GONE.into())
            }
        }
    }

    /// `open`, but not past `deadline`.
    pub async fn open_by(&self, deadline: tokio::time::Instant) -> Result<(), String> {
        tokio::time::timeout_at(deadline, self.open())
            .await
            .unwrap_or_else(|_| Err("the runtime did not become healthy again in time".into()))
    }

    /// Run `work`, a wait on the runtime, and drop it at once when the instance is gone.
    pub async fn while_alive<T>(
        &self,
        work: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        tokio::select! {
            biased;
            () = self.gone() => Err(GONE.into()),
            done = work => done,
        }
    }

    /// Ends when the instance is gone: it is `Down`, or another end was counted. A closed
    /// channel is a runtime manager that is gone too.
    async fn gone(&self) {
        let down = async {
            match self.ready.clone() {
                Some(mut rx) => drop(rx.wait_for(|s| *s == UpstreamState::Down).await),
                None => std::future::pending().await,
            }
        };
        let ended = async {
            match self.ended.clone() {
                Some(mut rx) => drop(rx.changed().await),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = down => {}
            () = ended => {}
        }
    }
}
