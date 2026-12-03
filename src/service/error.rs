//! Failures of the service helpers. `Display` is the operator-facing text (REQ-ERR-005/AC1).
//! `systemd::run` keeps `String`: `tests/systemctl_report.rs` reads it.

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("Missing critical Linux dependencies: {}", .0.join(", "))]
    MissingDependencies(Vec<String>),
}
