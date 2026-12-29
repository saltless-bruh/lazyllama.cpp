//! Port auditor: who holds the llama-server port (`ss`, run directly, never via `sh -c`).
use crate::events::Event;
use crate::process::tree_of;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;

/// The name of an unrenamed server, taken as the runtime's in every setup.
const SERVER_NAME: &str = "llama-server";
/// The kernel keeps this many bytes of a process name (`TASK_COMM_LEN` without the NUL).
const COMM_BYTES: usize = 15;

/// What may hold the port: a process named as a configured server, or one of the tree of the
/// runtime that the daemon supervises.
#[derive(Debug)]
pub struct Expected {
    names: Vec<String>,
    tree: Vec<u32>,
}

impl Expected {
    /// `servers` are the configured server files. The kernel names a process by the file name of
    /// the path that was executed (of a symlink, not of its target), cut to 15 bytes.
    /// `supervised` is the root of the daemon's own runtime tree, whatever its processes are
    /// called; `None` when the daemon supervises none.
    pub fn new<'a>(servers: impl IntoIterator<Item = &'a Path>, supervised: Option<u32>) -> Self {
        let comm = |path: &Path| {
            let name = path.file_name()?.as_bytes();
            let kept = &name[..name.len().min(COMM_BYTES)];
            Some(String::from_utf8_lossy(kept).into_owned())
        };
        let mut names = vec![SERVER_NAME.to_string()];
        names.extend(servers.into_iter().filter_map(comm));
        Expected {
            names,
            tree: supervised.map(tree_of).unwrap_or_default(),
        }
    }

    fn holds(&self, owner: &Owner) -> bool {
        self.names.iter().any(|n| n == owner.name)
            || owner.pid.is_some_and(|p| self.tree.contains(&p))
    }
}

/// One process that holds a listening socket, as `ss` shows it.
struct Owner<'a> {
    name: &'a str,
    pid: Option<u32>,
}

/// The owners of each socket in `ss -lptn` output that listens on exactly `port`. A socket whose
/// owner `ss` does not show has none.
fn listeners(port: u16, stdout: &str) -> Vec<Vec<Owner<'_>>> {
    let port = port.to_string();
    let on_port = |line: &&str| {
        let local = line.split_whitespace().nth(3);
        local.and_then(|a| a.rsplit_once(':')).map(|a| a.1) == Some(port.as_str())
    };
    let owner = |entry| {
        let (name, rest) = str::split_once(entry, "\",pid=")?;
        let pid = rest.split([',', ')']).next()?.parse().ok();
        Some(Owner { name, pid })
    };
    stdout
        .lines()
        .filter(on_port)
        // users:(("name",pid=1,fd=2),("name",pid=3,fd=4))
        .map(|line| line.split("(\"").skip(1).filter_map(owner).collect())
        .collect()
}

/// Map `ss -lptn` stdout to the status line. `None` means the command could not run.
pub fn port_status(port: u16, ss_stdout: Option<&str>, expected: &Expected) -> String {
    let Some(stdout) = ss_stdout else {
        return format!("Port {}: AUDIT ERROR", port);
    };
    let sockets = listeners(port, stdout);
    if sockets.is_empty() {
        return format!("Port {}: OFFLINE (Daemon Down)", port);
    }
    let other = sockets.iter().flatten().find(|o| !expected.holds(o));
    if let Some(owner) = other {
        format!("Port {}: BLOCKED BY [{}]", port, owner.name)
    } else if sockets.iter().any(Vec::is_empty) {
        format!("Port {}: BLOCKED BY [UNKNOWN (Requires Sudo?)]", port)
    } else {
        format!("Port {}: SECURE (llama-server bound)", port)
    }
}

/// Task E: audit `port` every 3 s and publish `Event::PortAudit`.
/// `expected` is asked anew for each audit: the config reloads and the runtime restarts.
pub fn spawn_port_audit<F: Future<Output = Expected> + Send>(
    tx: mpsc::Sender<Event>,
    port: u16,
    expected: impl Fn() -> F + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            // before `ss`: a tree that is newer than the sockets would judge an ended runtime
            let expected = expected().await;
            let output = tokio::process::Command::new("ss")
                .args(["-lptn", &format!("sport = :{port}")])
                .output()
                .await;
            // a failed `ss` printed nothing to judge: that is not an empty port
            let stdout = output
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
            let status_msg = port_status(port, stdout.as_deref(), &expected);
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx.send(Event::PortAudit(status_msg)).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// No configured server and no supervised runtime.
    fn plain(port: u16, ss: Option<&str>) -> String {
        port_status(port, ss, &Expected::new([], None))
    }

    #[test]
    fn port_status_empty_output_is_offline() {
        assert_eq!(plain(8080, Some("")), "Port 8080: OFFLINE (Daemon Down)");
    }
    #[test]
    fn port_status_llama_server_is_secure() {
        let ss = "LISTEN 0 512 127.0.0.1:8080 0.0.0.0:* users:((\"llama-server\",pid=9,fd=3))";
        assert_eq!(
            plain(8080, Some(ss)),
            "Port 8080: SECURE (llama-server bound)"
        );
    }
    #[test]
    fn port_status_other_process_is_blocked_by_name() {
        let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:* users:((\"python3\",pid=7,fd=5))";
        assert_eq!(plain(8080, Some(ss)), "Port 8080: BLOCKED BY [python3]");
    }
    #[test]
    fn port_status_holder_without_users_is_unknown() {
        let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*";
        assert_eq!(
            plain(8080, Some(ss)),
            "Port 8080: BLOCKED BY [UNKNOWN (Requires Sudo?)]"
        );
    }
    #[test]
    fn port_status_failed_command_is_audit_error() {
        assert_eq!(plain(8080, None), "Port 8080: AUDIT ERROR");
    }

    fn line(local: &str, users: &str) -> String {
        format!("LISTEN 0 512 {local} 0.0.0.0:* {users}\n")
    }
    const OURS: &str = "users:((\"llama-server\",pid=9,fd=3))";

    #[test]
    fn port_status_a_name_that_only_contains_llama_server_is_not_secure() {
        for name in ["llama-seize", "llama-server-x", "xllama-server"] {
            let ss = line(
                "127.0.0.1:8080",
                &format!("users:((\"{name}\",pid=7,fd=5))"),
            );
            assert_eq!(
                plain(8080, Some(&ss)),
                format!("Port 8080: BLOCKED BY [{name}]")
            );
        }
    }

    /// Each socket on the port is judged, not the output as a whole.
    #[test]
    fn port_status_every_listener_on_the_port_must_be_llama_server() {
        let ours = line("127.0.0.1:8080", OURS);
        let other = line("[::1]:8080", "users:((\"python3\",pid=7,fd=5))");
        assert_eq!(
            plain(8080, Some(&format!("{ours}{other}"))),
            "Port 8080: BLOCKED BY [python3]"
        );
        let unseen = line("[::1]:8080", "");
        assert_eq!(
            plain(8080, Some(&format!("{ours}{unseen}"))),
            "Port 8080: BLOCKED BY [UNKNOWN (Requires Sudo?)]"
        );
        let both = format!("{ours}{}", line("[::1]:8080", OURS));
        assert_eq!(
            plain(8080, Some(&both)),
            "Port 8080: SECURE (llama-server bound)"
        );
        // a socket that two processes hold
        let shared = line(
            "127.0.0.1:8080",
            "users:((\"llama-server\",pid=9,fd=3),(\"nc\",pid=8,fd=3))",
        );
        assert_eq!(plain(8080, Some(&shared)), "Port 8080: BLOCKED BY [nc]");
    }

    #[test]
    fn port_status_counts_only_the_exact_port() {
        let header = "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n";
        let other = format!("{header}{}", line("127.0.0.1:18080", OURS));
        assert_eq!(
            plain(8080, Some(&other)),
            "Port 8080: OFFLINE (Daemon Down)"
        );
    }

    fn status_of(name: &str, pid: u32, expected: &Expected) -> String {
        let ss = line(
            "127.0.0.1:8080",
            &format!("users:((\"{name}\",pid={pid},fd=3))"),
        );
        port_status(8080, Some(&ss), expected)
    }
    const SECURE: &str = "Port 8080: SECURE (llama-server bound)";

    #[test]
    fn port_status_takes_the_configured_server_names_and_no_other() {
        let servers = [
            Path::new("/opt/a/llama-server-performance"),
            Path::new("/opt/b/my-runtime"),
        ];
        let expected = Expected::new(servers, None);
        // as the kernel keeps them: at most 15 bytes
        for name in ["llama-server-pe", "my-runtime", "llama-server"] {
            assert_eq!(status_of(name, 7, &expected), SECURE, "{name}");
        }
        for name in ["llama-server-p", "llama-server-performance", "python3"] {
            assert_eq!(
                status_of(name, 7, &expected),
                format!("Port 8080: BLOCKED BY [{name}]")
            );
        }
    }

    /// A wrapper script can execute a file of any name.
    #[test]
    fn port_status_takes_a_process_of_the_supervised_tree_by_its_pid() {
        let own = std::process::id();
        let expected = Expected::new([], Some(own));
        assert_eq!(status_of("anything", own, &expected), SECURE);
        assert_eq!(
            status_of("anything", 1, &expected),
            "Port 8080: BLOCKED BY [anything]"
        );
    }

    /// The tree of `expected` must not be newer than the sockets that `ss` showed: the runtime
    /// can restart between the two. The listener of this test appears while `expected` runs.
    #[tokio::test]
    async fn the_expected_processes_are_read_before_ss_looks_at_the_port() {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let held = std::sync::Arc::new(std::sync::OnceLock::new());
        let (tx, mut rx) = mpsc::channel(1);
        let audit = spawn_port_audit(tx, port, move || {
            let held = held.clone();
            async move {
                held.get_or_init(|| std::net::TcpListener::bind(("127.0.0.1", port)).unwrap());
                Expected::new([], Some(std::process::id()))
            }
        });
        let first = rx.recv().await;
        audit.abort();
        let Some(Event::PortAudit(status)) = first else {
            panic!("no audit");
        };
        assert_eq!(status, format!("Port {port}: SECURE (llama-server bound)"));
    }
}
