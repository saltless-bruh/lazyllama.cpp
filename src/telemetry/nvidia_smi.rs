//! nvidia-smi single-field queries (extracted from `control_api` in T2.3).

async fn nvidia_query(field: &str) -> Option<f64> {
    let out = tokio::process::Command::new("nvidia-smi")
        .args([
            &format!("--query-gpu={}", field),
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse::<f64>()
        .ok()
}
pub(crate) async fn vram_total_gb() -> f64 {
    nvidia_query("memory.total").await.unwrap_or(1.0) / 1024.0
}
pub(crate) async fn vram_used_gb() -> f64 {
    nvidia_query("memory.used").await.unwrap_or(0.0) / 1024.0
}
