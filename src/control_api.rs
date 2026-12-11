//! Moved to crate::proxy; this re-export keeps existing imports working.
pub use crate::proxy::{
    ControlApi, EnsureOutcome, EnsureRequest, EnsureResponse, HANDLER_PATHS, ProfileMeta,
    ProgressSink, Stage, StatusOut, router, serve,
};
