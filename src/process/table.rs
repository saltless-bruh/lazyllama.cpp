//! Process table rows: parsing, merging GPU rows, and the inspector row filters.
use super::identity::identity;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub memory_bytes: u64,
    pub gpu_memory_bytes: Option<u64>,
    /// Why `gpu_memory_bytes` is `None` (INV-18: never a silent 0).
    pub gpu_memory_reason: Option<String>,
    pub command: Option<String>,
    pub start_time_ticks: u64,
    pub uid: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GpuApp {
    pub pid: u32,
    pub name: String,
    pub used_memory_bytes: Option<u64>,
    pub reason: Option<String>,
}

/// `nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader,nounits`
/// (`used_memory` is MiB; `[N/A]` and non-numbers become `None` with the raw text as the reason).
pub fn parse_compute_apps(csv: &str) -> Vec<GpuApp> {
    csv.lines()
        .filter_map(|line| {
            let mut f = line.split(',').map(str::trim);
            let pid = f.next()?.parse().ok()?;
            let name = f.next()?.to_string();
            let raw = f.next().unwrap_or("");
            let (used_memory_bytes, reason) = match raw.parse::<u64>() {
                Ok(mib) => (Some(mib * 1024 * 1024), None),
                Err(_) => (
                    None,
                    Some(format!("nvidia-smi reported {raw:?} for used_memory")),
                ),
            };
            Some(GpuApp {
                pid,
                name,
                used_memory_bytes,
                reason,
            })
        })
        .collect()
}

/// One entry per PID (REQ-PROC-002/AC1); GPU rows merge by PID. Rows keep input order.
pub fn table(raw: Vec<ProcessInfo>, gpu: &[GpuApp]) -> Vec<ProcessInfo> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<ProcessInfo> = raw.into_iter().filter(|p| seen.insert(p.pid)).collect();
    for g in gpu {
        if let Some(p) = out.iter_mut().find(|p| p.pid == g.pid) {
            p.gpu_memory_bytes = g.used_memory_bytes;
            p.gpu_memory_reason = g.reason.clone();
        } else if let Some(id) = identity(g.pid) {
            out.push(ProcessInfo {
                pid: g.pid,
                name: g.name.clone(),
                memory_bytes: 0,
                gpu_memory_bytes: g.used_memory_bytes,
                gpu_memory_reason: g.reason.clone(),
                command: None,
                start_time_ticks: id.start_time_ticks,
                uid: id.uid,
            });
        }
    }
    out
}

/// Build the raw table from sysinfo (name, memory, command) plus `/proc` identity.
pub fn snapshot_from_sysinfo(sys: &sysinfo::System) -> Vec<ProcessInfo> {
    sys.processes()
        .values()
        // sysinfo lists every thread as its own entry; a TID is not a process (REQ-PROC-002/AC1).
        .filter(|p| p.thread_kind().is_none())
        .filter_map(|p| {
            let pid = p.pid().as_u32();
            let id = identity(pid)?;
            let command = p
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            Some(ProcessInfo {
                pid,
                name: p.name().to_string_lossy().into_owned(),
                memory_bytes: p.memory(),
                gpu_memory_bytes: None,
                gpu_memory_reason: Some(NOT_A_GPU_PROCESS.into()),
                command: (!command.is_empty()).then_some(command),
                start_time_ticks: id.start_time_ticks,
                uid: id.uid,
            })
        })
        .collect()
}

/// Rows for the GPU inspector: those nvidia-smi reported memory for, or gave a reason it could not.
pub fn gpu_rows(all: &[ProcessInfo]) -> Vec<ProcessInfo> {
    all.iter()
        .filter(|p| {
            p.gpu_memory_bytes.is_some()
                || p.gpu_memory_reason
                    .as_deref()
                    .is_some_and(|r| r != NOT_A_GPU_PROCESS)
        })
        .cloned()
        .collect()
}

/// Rows for the CPU/RAM inspector: more than 1 MiB resident, largest first (one row per PID).
pub fn ram_rows(all: &[ProcessInfo]) -> Vec<ProcessInfo> {
    let mut rows: Vec<ProcessInfo> = all
        .iter()
        .filter(|p| p.memory_bytes > 1_048_576)
        .cloned()
        .collect();
    rows.sort_by_key(|p| std::cmp::Reverse(p.memory_bytes));
    rows
}

/// `gpu_memory_reason` for processes with no GPU involvement (not an error, not shown as GPU rows).
pub const NOT_A_GPU_PROCESS: &str = "not a GPU process";
