//! Runtime health (REQ-RT-016/AC1): alive, and `GET /health` answers OK within
//! `timeouts.health_probe_ms`. Also the port check before a managed start.
use crate::config::HEALTH_PROBE_MS;
use std::time::Duration;

/// The client for every request to a runtime. Loopback only: a proxy from the environment
/// (`HTTP_PROXY`, `ALL_PROXY`) must never see runtime traffic (INV-06). There is no fallback to
/// a default client, which would honor those variables.
pub fn loopback_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().no_proxy().build()
}

/// One probe of `http://127.0.0.1:<port>/health`.
pub async fn probe(http: &reqwest::Client, port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/health");
    match tokio::time::timeout(
        Duration::from_millis(HEALTH_PROBE_MS),
        http.get(&url).send(),
    )
    .await
    {
        Err(_) => Err(format!(
            "/health did not answer within {HEALTH_PROBE_MS} ms"
        )),
        Ok(Err(e)) => Err(format!("/health: {e}")),
        Ok(Ok(r)) if r.status().is_success() => Ok(()),
        Ok(Ok(r)) => Err(format!("/health answered {}", r.status())),
    }
}

/// Is `127.0.0.1:<port>` free? If not, the PID holding it when `ss` can tell.
pub async fn port_free(port: u16) -> Result<(), Option<u32>> {
    if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
        return Ok(());
    }
    Err(listeners(port).await.ok().and_then(|o| holder_pid(&o)))
}

/// The `ss -ltnp` lines of the listeners on `port`, or why `ss` gave none. No host path.
async fn listeners(port: u16) -> Result<String, String> {
    let mut ss = tokio::process::Command::new("ss");
    ss.args(["-ltnpH", &format!("sport = :{port}")])
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_millis(HEALTH_PROBE_MS), ss.output())
        .await
        .map_err(|_| format!("`ss` did not answer within {HEALTH_PROBE_MS} ms"))?
        .map_err(|e| format!("`ss` cannot be run ({})", e.kind()))?;
    if !out.status.success() {
        return Err(format!("`ss` failed ({})", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Why the holders of a port are not all known.
#[derive(Debug, thiserror::Error)]
pub enum HoldersError {
    /// A listener is there, and it is not one that this user can see into.
    #[error("`ss` names no process for the listener on port {0}")]
    Hidden(u16),
    /// Nothing is known either way: no listener is listed, or `ss` gave no list.
    #[error("{0}")]
    Unknown(String),
}

/// The PIDs that hold a listener which a connection to `127.0.0.1:<port>` can reach.
pub async fn loopback_holders(port: u16) -> Result<Vec<u32>, HoldersError> {
    loopback_holder_pids(&listeners(port).await.map_err(HoldersError::Unknown)?, port)
}

fn loopback_holder_pids(ss: &str, port: u16) -> Result<Vec<u32>, HoldersError> {
    let here = ["127.0.0.1", "0.0.0.0", "*"].map(|a| format!("{a}:{port}"));
    let reached = ss
        .lines()
        .filter(|l| l.split_whitespace().any(|f| here.iter().any(|h| h == f)));
    let pids: Option<Vec<u32>> = reached.map(holder_pid).collect();
    match pids {
        Some(pids) if !pids.is_empty() => Ok(pids),
        Some(_) => Err(HoldersError::Unknown(format!(
            "`ss` lists no listener on port {port}"
        ))),
        None => Err(HoldersError::Hidden(port)),
    }
}

/// The first `pid=N` in `ss -ltnp` output.
pub fn holder_pid(ss: &str) -> Option<u32> {
    let at = ss.find("pid=")?;
    ss[at + 4..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holder_pid_reads_ss_output() {
        let line =
            r#"LISTEN 0 1024 127.0.0.1:8080 0.0.0.0:* users:(("llama-server",pid=1448,fd=3))"#;
        assert_eq!(holder_pid(line), Some(1448));
        assert_eq!(holder_pid("LISTEN 0 1024 127.0.0.1:8080 0.0.0.0:*"), None);
    }

    /// Verifies: REQ-RT-023/AC3
    #[test]
    fn only_listeners_that_loopback_reaches_count_and_each_needs_a_pid() {
        let line = |local: &str, pid: &str| format!("LISTEN 0 9 {local} 0.0.0.0:* {pid}\n");
        let ours = line("127.0.0.1:90", r#"users:(("a",pid=7,fd=3))"#);
        let v6 = line("[::1]:90", r#"users:(("b",pid=8,fd=3))"#);
        let any = line("0.0.0.0:90", r#"users:(("c",pid=9,fd=3))"#);
        let pids = |ss: &str| loopback_holder_pids(ss, 90);
        assert_eq!(pids(&format!("{ours}{v6}")).ok(), Some(vec![7]));
        assert_eq!(pids(&format!("{ours}{any}")).ok(), Some(vec![7, 9]));
        let unknown = pids(&format!("{ours}{}", line("*:90", "")));
        assert!(matches!(unknown, Err(HoldersError::Hidden(90))));
        assert!(pids(&v6).is_err_and(|e| e.to_string().contains("lists no listener")));
    }
}
