//! Port auditor: who holds the llama-server port (`ss`, run directly, never via `sh -c`).
use crate::events::Event;
use std::time::Duration;
use tokio::sync::mpsc;

/// Map `ss -lptn` stdout to the status line. `None` means the command could not run.
pub fn port_status(port: u16, ss_stdout: Option<&str>) -> String {
    let Some(stdout) = ss_stdout else {
        return format!("Port {}: AUDIT ERROR", port);
    };
    let port_str = port.to_string();
    if stdout.trim().is_empty() || !stdout.contains(&port_str) {
        format!("Port {}: OFFLINE (Daemon Down)", port)
    } else if stdout.contains("llama-server") || stdout.contains("llama-se") {
        format!("Port {}: SECURE (llama-server bound)", port)
    } else {
        // Extract the actual process name
        let mut proc_name = "UNKNOWN (Requires Sudo?)".to_string();
        if let Some(users_idx) = stdout.find("users:((\"") {
            let start = users_idx + 9;
            if let Some(end) = stdout[start..].find('\"') {
                proc_name = stdout[start..start + end].to_string();
            }
        }
        format!("Port {}: BLOCKED BY [{}]", port, proc_name)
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
            let stdout = output
                .ok()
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
}
