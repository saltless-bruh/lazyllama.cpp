//! Process-control error and outcome types.
use crate::error::ErrorCode;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessError {
    /// The PID no longer is what the operator selected (or no longer exists).
    #[error("{0}")]
    Changed(String),
    /// Structurally or by ownership off limits.
    #[error("{0}")]
    Protected(String),
    /// The kernel refused or failed the signal itself.
    #[error("{0}")]
    Signal(String),
}
impl ProcessError {
    pub fn code(&self) -> ErrorCode {
        match self {
            ProcessError::Changed(_) | ProcessError::Signal(_) => ErrorCode::ProcessChanged,
            ProcessError::Protected(_) => ErrorCode::ProcessProtected,
        }
    }
    pub fn reason(&self) -> &str {
        match self {
            ProcessError::Changed(r) | ProcessError::Protected(r) | ProcessError::Signal(r) => r,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    Exited,
    StillRunning,
}
