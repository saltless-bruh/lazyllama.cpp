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
    Err(holder_pid(&listeners(port).await))
}

/// The `ss -ltnp` lines of the listeners on `port`; empty when `ss` cannot tell.
async fn listeners(port: u16) -> String {
    let out = tokio::process::Command::new("ss")
        .args(["-ltnpH", &format!("sport = :{port}")])
        .output()
        .await;
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The PIDs that hold a listener which a connection to `127.0.0.1:<port>` can reach. Empty
/// when there is none, or when one of them has no PID that `ss` can tell.
pub async fn loopback_holders(port: u16) -> Vec<u32> {
    loopback_holder_pids(&listeners(port).await, port)
}

fn loopback_holder_pids(ss: &str, port: u16) -> Vec<u32> {
    let here = ["127.0.0.1", "0.0.0.0", "*"].map(|a| format!("{a}:{port}"));
    let reached = ss
        .lines()
        .filter(|l| l.split_whitespace().any(|f| here.iter().any(|h| h == f)));
    reached
        .map(holder_pid)
        .collect::<Option<Vec<u32>>>()
        .unwrap_or_default()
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
        assert_eq!(loopback_holder_pids(&format!("{ours}{v6}"), 90), [7]);
        assert_eq!(loopback_holder_pids(&format!("{ours}{any}"), 90), [7, 9]);
        let unknown = format!("{ours}{}", line("*:90", ""));
        assert!(loopback_holder_pids(&unknown, 90).is_empty());
        assert!(loopback_holder_pids(&v6, 90).is_empty());
    }
}
