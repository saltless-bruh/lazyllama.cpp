//! Task B: hardware poller (CPU, RAM, GPU, processes), one `HardwareUpdate` per second.
use super::nvidia_smi::{NVIDIA_SMI, read_compute_apps, read_sample};
use crate::events::Event;
use crate::process;
use std::collections::HashMap;
use std::time::Duration;
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tokio::sync::mpsc;

pub fn spawn_hw_poller(
    tx_hw: mpsc::Sender<Event>,
    has_nvidia: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Note: sysinfo 0.30+ requires ProcessRefreshKind to get process memory
        use sysinfo::ProcessRefreshKind;
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything())
                .with_processes(ProcessRefreshKind::everything().without_tasks()),
        );

        let mut poll_count: u32 = 0;
        let mut gpu_failing = false;
        loop {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let refresh_users = poll_count.is_multiple_of(30);
            poll_count = poll_count.wrapping_add(1);
            // sysinfo refreshes and the /proc reads behind the process snapshot are blocking
            // syscalls: run them off the async workers, moving the System in and back out.
            let polled = tokio::task::spawn_blocking(move || sample_host(sys, refresh_users)).await;
            let Ok((returned_sys, host)) = polled else {
                return; // the blocking poll panicked: the System is gone, stop polling
            };
            let HostSample {
                ram_used,
                swap_used,
                swap_total,
                sys_uptime,
                cpu_cores,
                cpu_load,
                raw,
                users,
            } = host;
            sys = returned_sys;
            // NVIDIA metrics: a failed query is `None` plus ONE error event on the transition to
            // failing (not every second), never zeros (INV-18, REQ-ERR-005/AC1).
            let mut gpu = None;
            let mut gpu_apps = Vec::new();
            let mut gpu_problem: Option<String> = None;
            if has_nvidia {
                // Expanded query to grab 9 specific data points at once
                match read_sample(NVIDIA_SMI).await {
                    Ok(sample) => gpu = Some(sample),
                    Err(reason) => gpu_problem = Some(reason.to_string()),
                }
                // Processes: exact PIDs, merged into the table
                match read_compute_apps(NVIDIA_SMI).await {
                    Ok(stdout) => gpu_apps = process::parse_compute_apps(&stdout),
                    Err(reason) => {
                        gpu_problem.get_or_insert(reason.to_string());
                    }
                }
            }
            match (&gpu_problem, gpu_failing) {
                (Some(reason), false) => {
                    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                    let _ = tx_hw
                        .send(Event::Error {
                            source: "gpu".into(),
                            message: reason.clone(),
                        })
                        .await;
                }
                (None, true) => {
                    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                    let _ = tx_hw
                        .send(Event::LogLine(">>> GPU: telemetry restored".to_string()))
                        .await;
                }
                _ => {}
            }
            gpu_failing = gpu_problem.is_some();
            let Ok(processes) =
                tokio::task::spawn_blocking(move || process::table(raw, &gpu_apps)).await
            else {
                return;
            };

            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_hw
                .send(Event::HardwareUpdate {
                    ram_used,
                    cpu_load: cpu_load as u64,
                    gpu,
                    cpu_cores,
                    swap_used,
                    swap_total,
                    processes,
                    users,
                    sys_uptime,
                })
                .await;

            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_hw.send(Event::Tick).await;
        }
    })
}

/// One poll's synchronous host readings (blocking: runs on the blocking pool).
struct HostSample {
    ram_used: f64,
    swap_used: f64,
    swap_total: f64,
    sys_uptime: u64,
    cpu_cores: Vec<f32>,
    cpu_load: f32,
    raw: Vec<process::ProcessInfo>,
    users: HashMap<u32, String>,
}

/// Refresh sysinfo and read the process snapshot; hands the `System` back for the next poll.
fn sample_host(mut sys: System, refresh_users: bool) -> (System, HostSample) {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate};
    sys.refresh_cpu_specifics(CpuRefreshKind::everything());
    sys.refresh_memory();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::everything().without_tasks(),
    );

    // System Metrics
    let ram_used = sys.used_memory() as f64 / 1_073_741_824.0;
    let swap_used = sys.used_swap() as f64 / 1_073_741_824.0;
    let swap_total = sys.total_swap() as f64 / 1_073_741_824.0;
    let sys_uptime = System::uptime();

    let cpu_cores: Vec<f32> = sys.cpus().iter().map(|c| c.cpu_usage()).collect();
    let cpu_load = cpu_cores.iter().sum::<f32>() / cpu_cores.len() as f32;

    // One row per PID (BD-05): names are never a key.
    let raw = process::snapshot_from_sysinfo(&sys);

    // uid -> user name, refreshed on the first poll and every 30th after it
    let users = if refresh_users {
        sysinfo::Users::new_with_refreshed_list()
            .iter()
            .map(|u| (**u.id(), u.name().to_string()))
            .collect()
    } else {
        HashMap::new()
    };
    (
        sys,
        HostSample {
            ram_used,
            swap_used,
            swap_total,
            sys_uptime,
            cpu_cores,
            cpu_load,
            raw,
            users,
        },
    )
}
