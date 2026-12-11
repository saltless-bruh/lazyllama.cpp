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
    let out = tokio::process::Command::new("ss")
        .args(["-ltnpH", &format!("sport = :{port}")])
        .output()
        .await;
    Err(out
        .ok()
        .and_then(|o| holder_pid(&String::from_utf8_lossy(&o.stdout))))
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
}
