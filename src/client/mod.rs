//! The daemon client used by the TUI and the CLI (REQ-TUI-001/AC1, REQ-CLI-006): Unix socket
//! first, then loopback HTTP with the admin token. Only the documented API.
pub mod events;
pub mod transport;

pub use transport::{Client, ClientError, DAEMON_AT, Offline, connect};
