//! Port auditor: who holds the llama-server port (`ss`, run directly, never via `sh -c`).
use crate::events::Event;
use std::time::Duration;
use tokio::sync::mpsc;

/// The one process name that may hold the port.
const RUNTIME_NAME: &str = "llama-server";

/// The process names of each socket in `ss -lptn` output that listens on exactly `port`. A
/// socket whose owner `ss` does not show has none.
fn listeners(port: u16, stdout: &str) -> Vec<Vec<&str>> {
    let port = port.to_string();
    let on_port = |line: &&str| {
        let local = line.split_whitespace().nth(3);
        local.and_then(|a| a.rsplit_once(':')).map(|a| a.1) == Some(port.as_str())
    };
    stdout
        .lines()
        .filter(on_port)
        .map(|line| {
            // users:(("name",pid=1,fd=2),("name",pid=3,fd=4))
            let entries = line.split("(\"").skip(1);
            entries
                .filter_map(|e| Some(e.split_once("\",pid=")?.0))
                .collect()
        })
        .collect()
}

/// Map `ss -lptn` stdout to the status line. `None` means the command could not run.
pub fn port_status(port: u16, ss_stdout: Option<&str>) -> String {
    let Some(stdout) = ss_stdout else {
        return format!("Port {}: AUDIT ERROR", port);
    };
    let sockets = listeners(port, stdout);
    if sockets.is_empty() {
        return format!("Port {}: OFFLINE (Daemon Down)", port);
    }
    let other = sockets.iter().flatten().find(|n| **n != RUNTIME_NAME);
    if let Some(name) = other {
        format!("Port {}: BLOCKED BY [{}]", port, name)
    } else if sockets.iter().any(Vec::is_empty) {
        format!("Port {}: BLOCKED BY [UNKNOWN (Requires Sudo?)]", port)
    } else {
        format!("Port {}: SECURE (llama-server bound)", port)
    }
}

/// Task E: audit `port` every 3 s and publish `Event::PortAudit`.
pub fn spawn_port_audit(tx: mpsc::Sender<Event>, port: u16) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let output = tokio::process::Command::new("ss")
                .args(["-lptn", &format!("sport = :{port}")])
                .output()
                .await;
            // a failed `ss` printed nothing to judge: that is not an empty port
            let stdout = output
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
            let status_msg = port_status(port, stdout.as_deref());
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx.send(Event::PortAudit(status_msg)).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_empty_output_is_offline() {
        assert_eq!(
            port_status(8080, Some("")),
            "Port 8080: OFFLINE (Daemon Down)"
        );
    }
    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_llama_server_is_secure() {
        let ss = "LISTEN 0 512 127.0.0.1:8080 0.0.0.0:* users:((\"llama-server\",pid=9,fd=3))";
        assert_eq!(
            port_status(8080, Some(ss)),
            "Port 8080: SECURE (llama-server bound)"
        );
    }
    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_other_process_is_blocked_by_name() {
        let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:* users:((\"python3\",pid=7,fd=5))";
        assert_eq!(
            port_status(8080, Some(ss)),
            "Port 8080: BLOCKED BY [python3]"
        );
    }
    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_holder_without_users_is_unknown() {
        let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*";
        assert_eq!(
            port_status(8080, Some(ss)),
            "Port 8080: BLOCKED BY [UNKNOWN (Requires Sudo?)]"
        );
    }
    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_failed_command_is_audit_error() {
        assert_eq!(port_status(8080, None), "Port 8080: AUDIT ERROR");
    }

    fn line(local: &str, users: &str) -> String {
        format!("LISTEN 0 512 {local} 0.0.0.0:* {users}\n")
    }
    const OURS: &str = "users:((\"llama-server\",pid=9,fd=3))";

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_a_name_that_only_contains_llama_server_is_not_secure() {
        for name in ["llama-seize", "llama-server-x", "xllama-server"] {
            let ss = line(
                "127.0.0.1:8080",
                &format!("users:((\"{name}\",pid=7,fd=5))"),
            );
            assert_eq!(
                port_status(8080, Some(&ss)),
                format!("Port 8080: BLOCKED BY [{name}]")
            );
        }
    }

    /// Each socket on the port is judged, not the output as a whole.
    ///
    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_every_listener_on_the_port_must_be_llama_server() {
        let ours = line("127.0.0.1:8080", OURS);
        let other = line("[::1]:8080", "users:((\"python3\",pid=7,fd=5))");
        assert_eq!(
            port_status(8080, Some(&format!("{ours}{other}"))),
            "Port 8080: BLOCKED BY [python3]"
        );
        let unseen = line("[::1]:8080", "");
        assert_eq!(
            port_status(8080, Some(&format!("{ours}{unseen}"))),
            "Port 8080: BLOCKED BY [UNKNOWN (Requires Sudo?)]"
        );
        let both = format!("{ours}{}", line("[::1]:8080", OURS));
        assert_eq!(
            port_status(8080, Some(&both)),
            "Port 8080: SECURE (llama-server bound)"
        );
        // a socket that two processes hold
        let shared = line(
            "127.0.0.1:8080",
            "users:((\"llama-server\",pid=9,fd=3),(\"nc\",pid=8,fd=3))",
        );
        assert_eq!(
            port_status(8080, Some(&shared)),
            "Port 8080: BLOCKED BY [nc]"
        );
    }

    /// Verifies: REQ-ARCH-006/AC2
    #[test]
    fn port_status_counts_only_the_exact_port() {
        let header = "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n";
        let other = format!("{header}{}", line("127.0.0.1:18080", OURS));
        assert_eq!(
            port_status(8080, Some(&other)),
            "Port 8080: OFFLINE (Daemon Down)"
        );
    }
}
