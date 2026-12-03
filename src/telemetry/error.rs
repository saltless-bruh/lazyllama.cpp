//! Why a GPU query failed. `Display` is the reason the poller reports (REQ-ERR-005/AC1).

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    /// The sample query ran but its output did not parse (`gpu::parse_sample` keeps a `String`).
    #[error("{0}")]
    Parse(String),
    #[error("nvidia-smi exited with {0}")]
    SampleExit(std::process::ExitStatus),
    #[error("cannot run nvidia-smi: {0}")]
    SampleSpawn(#[source] std::io::Error),
    #[error("nvidia-smi (compute apps) exited with {0}")]
    AppsExit(std::process::ExitStatus),
    #[error("cannot run nvidia-smi (compute apps): {0}")]
    AppsSpawn(#[source] std::io::Error),
}
