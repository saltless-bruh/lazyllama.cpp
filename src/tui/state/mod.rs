//! TUI state: `App` and `ProcPane`.
mod panels;
mod processes;
use crate::process::{ProcessInfo, Target};
pub use panels::{Panels, Params, TunerState};
use ratatui::widgets::ListState;
use std::collections::{HashMap, VecDeque};

/// Which process list a cursor or action belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcPane {
    Gpu,
    Sys,
}

#[derive(Default)]
pub struct App {
    pub should_quit: bool,

    // --- System Info State ---
    pub cpu_name: String,
    pub cpu_core_count: usize,
    pub gpu_name: String,
    pub has_nvidia: bool,

    // CLI Configurations
    pub host: String,
    pub port: u16,
    pub service_name: String,

    // Telemetry State
    pub vram_used: f64,
    pub vram_total: f64,
    pub ram_used: f64,
    pub ram_total: f64,

    // CPU Sparkline history (storing the last 100 data points)
    pub cpu_history: Vec<u64>,

    // Deep-Dive Telemetry
    /// False until nvidia-smi has produced a parsable sample, and while it is failing: the GPU
    /// numbers below are then not measurements and the UI shows `n/a` (INV-18).
    pub gpu_measured: bool,
    pub gpu_temp: i32,
    pub gpu_power: String,
    pub gpu_processes: Vec<ProcessInfo>,
    pub cpu_cores: Vec<f32>,
    pub swap_used: f64,
    pub swap_total: f64,
    pub sys_processes: Vec<ProcessInfo>,
    /// uid → user name for the process rows.
    pub users: HashMap<u32, String>,
    pub show_gpu_inspector: bool,
    pub show_sys_inspector: bool,
    pub gpu_util: String,
    pub vram_util: String,
    pub gpu_fan: String,
    pub gpu_clocks: String,
    pub sys_uptime: u64,

    // --- Process Sniper State ---
    pub gpu_proc_state: ListState,
    pub sys_proc_state: ListState,
    /// The PID the operator highlighted in each list. The rows re-sort every poll, so an index
    /// cannot identify the target; `x`/`X` act on this PID's current row (REQ-TUI-010/AC1).
    pub gpu_selected_pid: Option<u32>,
    pub sys_selected_pid: Option<u32>,
    /// SIGKILL awaiting the operator's `y` (REQ-PROC-003/AC2).
    pub pending_kill: Option<Target>,
    /// Bottom-line prompt shown while `pending_kill` is set.
    pub confirm_line: Option<String>,
    /// A disruptive action awaiting `y` (REQ-TUI-013).
    pub pending_disruption: Option<crate::tui::action::Action>,
    /// The daemon's request counts for that prompt; `None` until it answers.
    pub requests: Option<Option<crate::proxy::RequestCounts>>,
    /// Numbers the confirmation prompts, so a late reply never fills another prompt.
    pub prompt: u64,
    /// Whether that prompt says that the runtime is stopped.
    pub prompt_stopped: bool,
    /// The stop mark of that prompt: the change it confirms carries it.
    pub prompt_mark: Option<String>,
    /// `process.term_grace_ms`: how long SIGTERM is awaited before offering SIGKILL.
    pub term_grace_ms: u64,

    // Search State
    pub is_searching: bool,
    pub search_query: String,

    // What the hot-swap deck shows and records about the model it would load.
    pub current_ngl: i32,
    pub current_ctx: i32,

    /// The data and cursors of the F2, F3 and F4 screens.
    pub panels: Panels,

    /// Bearer from the env var named by `client_key_env`; never a literal (REQ-SEC-013).
    pub client_bearer: Option<String>,
    /// The raw router's own `--api-key` (`infer_bearer`), used only for the direct hot-swap call.
    pub infer_bearer: Option<String>,
    /// Scrubs secrets from every log line and crash dump (REQ-SEC-006/AC1).
    pub redactor: crate::proxy::auth::Redactor,

    // Help Menu State
    pub show_help: bool,

    // --- API Interrogator State ---
    pub console_focused: bool,
    pub console_input: String,
    pub console_cursor: usize,
    pub console_history: Vec<String>,
    pub history_index: usize,
    pub last_api_result: String,
    pub last_ttft: u128,
    /// Interrogator result: measured, estimated or `n/a` (REQ-TUI-006/007).
    pub last_metrics: crate::model::interrogate::Metrics,
    /// Port of LazyLlama's own endpoint; the interrogator goes through it (REQ-TUI-007/AC1).
    pub control_port: u16,

    // --- Bottom Deck State ---
    pub bottom_tab_mode: u8, // 0: Interrogator, 1: Hot-Swap
    pub hot_swap_state: ListState,
    pub available_models: Vec<String>,
    pub active_model: String,
    /// Latest background failure, shown in the log header (REQ-ERR-005/AC1)
    pub last_error: Option<String>,

    pub port_status: String,
    pub logs: VecDeque<String>,
    pub log_state: ListState,
    pub auto_scroll: bool,

    /// Which F-key screen is shown (REQ-TUI-003).
    pub screen: Screen,
    /// `Some(endpoints tried)` while the daemon is unreachable (REQ-TUI-001/AC2, REQ-DMN-007/AC2).
    pub offline: Option<Vec<String>>,
}

/// The F-key screens that exist in this version: F1 to F4, F6 Processes, F7 Logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    #[default]
    Overview,
    Runtime,
    Models,
    Tuner,
    Processes,
    Logs,
}

impl App {
    #[expect(
        clippy::too_many_arguments,
        reason = "App::new is restructured by the P2 TUI decomposition (T2.7)"
    )]
    pub fn new(
        cpu_name: String,
        cpu_core_count: usize,
        ram_total: f64,
        gpu_name: String,
        vram_total: f64,
        has_nvidia: bool,
        host: String,
        port: u16,
        service_name: String,
        default_ngl: i32,
        default_ctx: i32,
    ) -> Self {
        let mut app = Self {
            cpu_name,
            cpu_core_count,
            gpu_name,
            has_nvidia,
            vram_total,
            ram_total,
            host,
            service_name,
            current_ngl: default_ngl,
            current_ctx: default_ctx,
            port,
            port_status: format!("Port {}: SCANNING...", port),
            ..Self::default()
        };
        app.init_telemetry();
        app.init_console();
        app.init_deck();
        app
    }

    /// Telemetry panes start empty: nothing measured yet.
    fn init_telemetry(&mut self) {
        self.vram_util = "0%".to_string();
        self.cpu_history = vec![0; 100];
        self.cpu_cores = vec![0.0; 16];
        self.gpu_power = "0W".to_string();
        self.gpu_util = "0%".to_string();
        self.gpu_fan = "0%".to_string();
        self.gpu_clocks = "0 MHz".to_string();
        self.logs = VecDeque::with_capacity(100);
        self.swap_total = 1.0;
        self.sys_uptime = 0;
        self.term_grace_ms = crate::config::ProcessCfg::default().term_grace_ms;
        self.auto_scroll = true;
        self.log_state.select(Some(0));
    }

    /// Console input line, history from disk, and the Interrogator placeholder text.
    fn init_console(&mut self) {
        // Read-only fallback to the pre-rename history; saving always writes the new path.
        let history_file = crate::config::legacy::readable(
            crate::storage::history::history_path(&|k| std::env::var(k).ok()),
            "history",
            &mut Vec::new(),
        );
        self.console_history
            .extend(crate::storage::history::load_history(&history_file));
        self.history_index = self.console_history.len();
        self.console_input =
            r#"{"model": "None", "messages": [{"role": "user", "content": "ping"}]}"#.to_string();
        self.console_cursor = self.console_input.chars().count();
        self.last_api_result = "Ready. Press 'i' to focus console, Enter to fire.".to_string();
    }

    /// Take the daemon's host facts and settings when the client (re)attaches.
    pub fn apply_session(&mut self, s: &crate::daemon::admin::SessionInfo) {
        let (h, c) = (&s.host, &s.settings);
        self.cpu_name = h.cpu_name.clone();
        self.cpu_core_count = h.cpu_cores;
        self.ram_total = h.ram_total_gb;
        self.gpu_name = h.gpu_name.clone();
        self.vram_total = h.vram_total_gb;
        self.has_nvidia = h.has_nvidia;
        self.host = c.host.clone();
        self.port = c.port;
        self.service_name = c.service_name.clone();
        self.term_grace_ms = c.term_grace_ms;
        self.control_port = c.control_port;
        if self.logs.is_empty() {
            for l in &s.recent_logs {
                self.add_log(l.clone());
            }
        }
        self.offline = None;
    }

    /// Bottom deck (Interrogator vs Hot-Swap) and control-plane defaults.
    fn init_deck(&mut self) {
        self.control_port = 8765;
        self.active_model = "None".to_string();
    }

    /// Take one poll's nvidia-smi sample. `None` leaves the old numbers in place but marks them
    /// unmeasured, so the panes render `n/a` instead of a stale or zero value (INV-18).
    pub fn apply_gpu_sample(&mut self, sample: Option<crate::gpu::GpuSample>) {
        let Some(s) = sample else {
            self.gpu_measured = false;
            return;
        };
        self.gpu_measured = true;
        self.vram_used = s.vram_used_gb;
        self.gpu_temp = s.temp_c;
        self.gpu_power = s.power;
        self.gpu_util = s.util;
        self.vram_util = s.vram_util;
        self.gpu_fan = s.fan;
        self.gpu_clocks = s.clocks;
    }

    pub fn add_log(&mut self, log: String) {
        let log = self.redactor.redact(&log);
        if self.logs.len() == 100 {
            self.logs.pop_front();
        }
        self.logs.push_back(log);
        if self.auto_scroll {
            self.log_state
                .select(Some(self.logs.len().saturating_sub(1)));
        }
    }

    /// Crash-dump body written by Ctrl+D; logs are already redacted by `add_log`.
    pub fn crash_dump_text(&self, timestamp: &str) -> String {
        let cpu_load = self.cpu_history.last().copied().unwrap_or(0);
        let mut content = format!(
            "--- LAZYLLAMA CRASH DUMP [{}] ---\n\nTARGET MODEL: {}\nVRAM USAGE:   {:.2} / {:.2} GB\nRAM USAGE:    {:.2} / {:.2} GB\nGPU TEMP:     {} C\nGPU POWER:    {}\nCPU LOAD:     {}%\n\n--- RECENT LOGS ---\n",
            timestamp,
            self.active_model,
            self.vram_used,
            self.vram_total,
            self.ram_used,
            self.ram_total,
            self.gpu_temp,
            self.gpu_power,
            cpu_load
        );
        for log in &self.logs {
            content.push_str(&self.redactor.redact(log));
            content.push('\n');
        }
        content
    }

    pub fn scroll_logs_up(&mut self) {
        self.auto_scroll = false;
        let i = match self.log_state.selected() {
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        self.log_state.select(Some(i));
    }

    pub fn scroll_logs_down(&mut self) {
        let i = match self.log_state.selected() {
            Some(i) => {
                if i >= self.logs.len().saturating_sub(1) {
                    self.auto_scroll = true;
                    self.logs.len().saturating_sub(1)
                } else {
                    i + 1
                }
            }
            None => 0,
        };
        self.log_state.select(Some(i));
    }
}
