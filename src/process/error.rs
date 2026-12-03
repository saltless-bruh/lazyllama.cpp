//! Process-control error and outcome types.
use crate::error::ErrorCode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessError {
    /// The PID no longer is what the operator selected (or no longer exists).
    Changed(String),
    /// Structurally or by ownership off limits.
    Protected(String),
    /// The kernel refused or failed the signal itself.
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
impl std::fmt::Display for ProcessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}
impl std::error::Error for ProcessError {}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    Exited,
    StillRunning,
}
