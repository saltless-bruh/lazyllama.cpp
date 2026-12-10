//! Daemon logging (REQ-DMN-010): `tracing` with levels, a `RUST_LOG` filter (default
//! `saltnitor=info`), no color off a terminal, and no timestamps under journald (it adds its own).
use tracing_subscriber::EnvFilter;

pub const DEFAULT_FILTER: &str = "saltnitor=info";

/// Install the subscriber once; a second call (tests) is a no-op.
pub fn init() {
    use std::io::IsTerminal;
    let filter = std::env::var("RUST_LOG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_FILTER));
    let journald = std::env::var_os("JOURNAL_STREAM").is_some();
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stdout)
        .with_ansi(std::io::stdout().is_terminal())
        .with_target(false);
    // ignored: Err only when a subscriber is already installed
    let _ = if journald {
        builder.without_time().try_init()
    } else {
        builder.try_init()
    };
}
