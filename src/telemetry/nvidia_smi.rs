//! nvidia-smi single-field queries (extracted from `control_api` in T2.3).
use super::error::TelemetryError;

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
/// VRAM in use, MiB; `None` when it could not be read (INV-18).
pub(crate) async fn vram_used_mb() -> Option<f64> {
    nvidia_query("memory.used").await
}
pub(crate) async fn vram_used_gb() -> f64 {
    nvidia_query("memory.used").await.unwrap_or(0.0) / 1024.0
}

/// The GPU tool every poller shells out to; tests pass a different name.
pub const NVIDIA_SMI: &str = "nvidia-smi";

const DEVICE_QUERY: &str = "--query-gpu=name,memory.total";
const SAMPLE_QUERY: &str = "--query-gpu=memory.used,temperature.gpu,power.draw,power.limit,utilization.gpu,utilization.memory,fan.speed,clocks.gr,clocks.mem";
const COMPUTE_APPS_QUERY: &str = "--query-compute-apps=pid,process_name,used_memory";
const CSV: &str = "--format=csv,noheader,nounits";

/// Result of the start-up probe for the card's name and total VRAM.
#[derive(Debug, Clone, PartialEq)]
pub enum GpuProbe {
    Found {
        name: String,
        vram_total_gb: f64,
    },
    /// Binary absent: a CPU-only host is legitimate, no note is logged.
    NotInstalled,
    /// The operator-facing reason, already prefixed with `GPU probe: `.
    Failed(String),
}

/// Probe the card with `bin`; the total VRAM is in GB, as `gpu::parse_device` returns it.
pub async fn probe_device(bin: &str) -> GpuProbe {
    match tokio::process::Command::new(bin)
        .args([DEVICE_QUERY, CSV])
        .output()
        .await
    {
        Ok(output) if output.status.success() => {
            match super::gpu::parse_device(&String::from_utf8_lossy(&output.stdout)) {
                Ok((name, total_gb)) => GpuProbe::Found {
                    name,
                    vram_total_gb: total_gb,
                },
                Err(reason) => GpuProbe::Failed(format!("GPU probe: {reason}")),
            }
        }
        Ok(output) => GpuProbe::Failed(format!(
            "GPU probe: nvidia-smi exited with {}",
            output.status
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => GpuProbe::NotInstalled,
        Err(e) => GpuProbe::Failed(format!("GPU probe: cannot run nvidia-smi: {e}")),
    }
}

/// One nine-field sample. `Err` carries the reason the poller reports.
pub(crate) async fn read_sample(bin: &str) -> Result<super::gpu::GpuSample, TelemetryError> {
    match tokio::process::Command::new(bin)
        .args([SAMPLE_QUERY, CSV])
        .output()
        .await
    {
        Ok(o) if o.status.success() => {
            super::gpu::parse_sample(&String::from_utf8_lossy(&o.stdout))
                .map_err(TelemetryError::Parse)
        }
        Ok(o) => Err(TelemetryError::SampleExit(o.status)),
        Err(e) => Err(TelemetryError::SampleSpawn(e)),
    }
}

/// Raw stdout of the compute-apps query (exact PIDs), or the reason it failed.
pub(crate) async fn read_compute_apps(bin: &str) -> Result<String, TelemetryError> {
    match tokio::process::Command::new(bin)
        .args([COMPUTE_APPS_QUERY, CSV])
        .output()
        .await
    {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).into_owned()),
        Ok(o) => Err(TelemetryError::AppsExit(o.status)),
        Err(e) => Err(TelemetryError::AppsSpawn(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-ARCH-006/AC1
    #[tokio::test]
    async fn probe_missing_binary_is_not_installed() {
        assert!(matches!(
            probe_device("lazyllama-no-such-binary").await,
            GpuProbe::NotInstalled
        ));
    }
}
