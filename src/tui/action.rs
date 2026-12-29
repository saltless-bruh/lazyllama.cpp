//! What a key press asks the outside world to do. Mode `keys.rs` files change UI state and
//! return one of these; only `dispatch.rs` carries it out.
use crate::process::{ProcessInfo, Target};
use serde_json::Value;
use std::collections::BTreeMap;

pub enum Action {
    /// `x` / Delete in an inspector.
    Terminate(ProcessInfo),
    /// `y` after `X` armed the kill confirmation.
    ConfirmKill(Target),
    /// Enter on the tuner: the changed params of a profile; `None` removes one.
    ApplyTuner {
        profile: String,
        params: BTreeMap<String, Option<Value>>,
        /// Whether the runtime holds the profile's model now, as the daemon last said; `None`:
        /// the daemon could not tell.
        resident: Option<bool>,
        /// Applying these params restarts the runtime, not only the model.
        restart: bool,
    },
    /// The tuner's `b`: derive the baseline profile under a new ID.
    DeriveBaseline { profile: String, new_id: String },
    /// A screen needs its data from the daemon.
    Fetch(Fetch),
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

/// What the F2, F3 and F4 screens ask the daemon for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetch {
    Runtimes,
    Models,
    /// The tuner's controls for this profile; the daemon picks one for an unknown ID.
    Tuner(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceVerb {
    Start,
    Stop,
    Restart,
}
