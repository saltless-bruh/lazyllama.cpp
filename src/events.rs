use crate::process::ProcessInfo;
use crossterm::event::KeyEvent;
use std::collections::HashMap;

/// Defines all possible events that can trigger a state change or render.
#[derive(Debug)]
pub enum Event {
    /// A hardware telemetry update from sysinfo/nvidia-smi
    HardwareUpdate {
        ram_used: f64,
        cpu_load: u64,
        /// This poll's nvidia-smi sample; `None` when there is no GPU or the query failed (the
        /// failure itself is reported once through `Event::Error`, never shown as zeros).
        gpu: Option<crate::gpu::GpuSample>,
        cpu_cores: Vec<f32>,
        swap_used: f64,
        swap_total: f64,
        /// One row per PID, GPU memory merged in (REQ-PROC-001/002).
        processes: Vec<ProcessInfo>,
        /// uid → user name; empty on polls that did not refresh it.
        users: HashMap<u32, String>,
        sys_uptime: u64,
    },
    /// A new line intercepted from journalctl
    LogLine(String),
    /// A keyboard input from the user
    Key(KeyEvent),
    /// A scheduled tick to force a UI refresh
    Tick,
    // --- Live Streaming Events ---
    ApiStreamStart {
        ttft_ms: u128,
    },
    ApiStreamChunk(String),
    ApiStreamEnd {
        metrics: crate::model::interrogate::Metrics,
        status: String,
    },

    /// The daemon's request counts, asked when a disruptive key is pressed (REQ-TUI-013).
    /// `prompt` says which confirmation asked; `None` counts: they could not be fetched.
    /// What the daemon said of its stops when the prompt `prompt` was opened (CR-24).
    PromptMark {
        prompt: u64,
        mark: Option<String>,
        stopped: bool,
    },
    Requests {
        prompt: u64,
        counts: Option<crate::proxy::RequestCounts>,
    },
    ModelsFetched(Vec<String>),
    PortAudit(String),
    /// Control API → the currently-resident model changed (reflects headless swaps in the TUI)
    ActiveModelSet(String),
    /// Client side: no model is resident any more.
    ActiveModelCleared,
    /// How the startup preload ended (REQ-DMN-012/AC2). It goes through the event channel so
    /// that the resident profile is in the daemon state before "preloaded" is.
    StartupResidency(Result<(), String>),
    /// A supervised daemon task ended (REQ-ERR-004/AC2); `restartable` says whether it restarts.
    TaskFailed {
        name: String,
        error: String,
        restartable: bool,
    },
    /// Proxy → a model load began / ended (drives `daemon_state`, REQ-DMN-007/AC1).
    LoadStarted {
        profile: String,
    },
    LoadFinished {
        profile: String,
        outcome: LoadOutcome,
    },
    /// Client side: the daemon stopped answering; the endpoints that were tried (REQ-TUI-001/AC2).
    Offline(Vec<String>),
    /// Client side: (re)attached to the daemon.
    Online(Box<crate::daemon::admin::SessionInfo>),
    /// Client side: the daemon's answer to a screen's request or to a tuner action.
    View(Box<ViewReply>),
    /// A background failure the operator must see (REQ-ERR-005/AC1)
    Error {
        source: String,
        message: String,
    },
}

/// What the daemon answered; `Err` holds its message.
#[derive(Debug)]
pub enum ViewReply {
    Runtimes(Result<serde_json::Value, String>),
    Models(Result<serde_json::Value, String>),
    /// `asked` is the profile that was asked for, so a late answer is not shown.
    Tuner {
        asked: Option<String>,
        result: Result<serde_json::Value, String>,
    },
    /// `POST /admin/profile/{id}/params`, with what was asked: the answer may come long after.
    Applied {
        profile: String,
        sent: std::collections::BTreeMap<String, Option<serde_json::Value>>,
        result: Result<serde_json::Value, String>,
    },
    /// `POST /admin/profile/derive-baseline`.
    Derived(Result<serde_json::Value, String>),
}

/// How a model load ended.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadOutcome {
    Ok,
    Oom,
    Failed(String),
}
