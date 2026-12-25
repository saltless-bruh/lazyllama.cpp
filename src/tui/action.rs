//! What a key press asks the outside world to do. Mode `keys.rs` files change UI state and
//! return one of these; only `dispatch.rs` carries it out.
use crate::process::{ProcessInfo, Target};

pub enum Action {
    /// `x` / Delete in an inspector.
    Terminate(ProcessInfo),
    /// `y` after `X` armed the kill confirmation.
    ConfirmKill(Target),
    ApplyTuner {
        section: String,
        kv: Vec<(String, String)>,
    },
    /// Enter on the hot-swap deck.
    HotSwap(String),
    /// Enter on the console input.
    Interrogate(String),
    /// Dashboard `S` / `X` / `R`.
    Service(ServiceVerb),
    /// Ctrl+K.
    KillSwitch,
    /// Ctrl+D.
    CrashDump,
    /// A disruptive key was held for confirmation: fetch the request counts.
    AskRequests(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceVerb {
    Start,
    Stop,
    Restart,
}
