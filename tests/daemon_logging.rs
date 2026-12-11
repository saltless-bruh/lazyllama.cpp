#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.11: the daemon logs through `tracing` and honors `RUST_LOG`.
mod common;

use common::{DaemonProc, free_control_port};
use std::time::Duration;

async fn log_with(filter: &str) -> String {
    let d = DaemonProc::start_with(free_control_port(), "", &[("RUST_LOG", filter)]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    d.log()
}

/// Verifies: REQ-DMN-010/AC1
#[tokio::test]
async fn rust_log_filter_is_honored() {
    let debug = log_with("lazyllama=debug").await;
    assert!(
        debug.contains("listeners bound"),
        "debug line missing:\n{debug}"
    );
    assert!(debug.contains("daemon ready"), "{debug}");
    assert!(
        debug.contains("DEBUG") && debug.contains("INFO"),
        "levels are shown:\n{debug}"
    );

    let warn = log_with("lazyllama=warn").await;
    assert!(
        !warn.contains("listeners bound"),
        "debug line leaked:\n{warn}"
    );
    assert!(!warn.contains("daemon ready"), "info line leaked:\n{warn}");

    let default = log_with("").await;
    assert!(
        default.contains("daemon ready") && !default.contains("listeners bound"),
        "{default}"
    );
}
