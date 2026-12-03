//! Host memory readings from /proc/meminfo (extracted from `control_api` in T2.3).

pub(crate) fn total_ram_gb() -> f64 {
    meminfo_kb("MemTotal:")
        .map(|kb| kb / 1_048_576.0)
        .unwrap_or(1.0)
}
pub(crate) fn free_ram_gb() -> f64 {
    meminfo_kb("MemAvailable:")
        .map(|kb| kb / 1_048_576.0)
        .unwrap_or(0.0)
}
fn meminfo_kb(key: &str) -> Option<f64> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find(|l| l.starts_with(key))?
        .split_whitespace()
        .nth(1)?
        .parse::<f64>()
        .ok()
}
