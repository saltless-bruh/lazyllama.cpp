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

/// What the pre-flight scan reads of the host: the CPU list and total RAM.
pub(crate) fn host_system() -> sysinfo::System {
    let mut sys = sysinfo::System::new();
    sys.refresh_cpu_specifics(sysinfo::CpuRefreshKind::nothing());
    sys.refresh_memory_specifics(sysinfo::MemoryRefreshKind::nothing().with_ram());
    sys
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

#[cfg(test)]
mod tests {
    use super::{host_info, host_system};

    /// Verifies: REQ-NFR-004/AC1
    ///
    /// The scan before the daemon binds reads no process of the host, and says of the host
    /// what a full scan says.
    #[test]
    fn the_start_up_scan_reads_no_process() {
        let scan = host_system();
        assert_eq!(scan.processes().len(), 0);
        let full = sysinfo::System::new_all();
        assert_eq!(host_info(&scan), host_info(&full));
        assert!(!scan.cpus().is_empty() && scan.total_memory() > 0);
    }
}
