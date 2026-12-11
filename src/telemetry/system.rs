//! Host memory readings from /proc/meminfo (extracted from `control_api` in T2.3).

pub(crate) async fn total_ram_gb() -> f64 {
    meminfo_kb("MemTotal:")
        .await
        .map(|kb| kb / 1_048_576.0)
        .unwrap_or(1.0)
}
pub(crate) async fn free_ram_gb() -> f64 {
    meminfo_kb("MemAvailable:")
        .await
        .map(|kb| kb / 1_048_576.0)
        .unwrap_or(0.0)
}
async fn meminfo_kb(key: &str) -> Option<f64> {
    tokio::fs::read_to_string("/proc/meminfo")
        .await
        .ok()?
        .lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse::<f64>()
        .ok()
}

/// Static host facts read once at start-up.
#[derive(Debug, Clone, PartialEq)]
pub struct HostInfo {
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub ram_total_gb: f64,
}

/// The pre-flight hardware scan: CPU brand, logical core count and total RAM.
pub fn host_info(sys: &sysinfo::System) -> HostInfo {
    HostInfo {
        cpu_name: sys
            .cpus()
            .first()
            .map(|c| c.brand().to_string())
            .unwrap_or_else(|| "Unknown CPU".to_string()),
        cpu_cores: sys.cpus().len(),
        ram_total_gb: sys.total_memory() as f64 / 1_073_741_824.0,
    }
}
