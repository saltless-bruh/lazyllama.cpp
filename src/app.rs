use crate::process::{self, ProcessInfo, Target};
use ratatui::widgets::ListState;
use std::collections::{HashMap, VecDeque};

/// Which process list a cursor or action belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcPane {
    Gpu,
    Sys,
}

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
    /// `process.term_grace_ms`: how long SIGTERM is awaited before offering SIGKILL.
    pub term_grace_ms: u64,

    // Search State
    pub is_searching: bool,
    pub search_query: String,

    // Config Tuner State
    pub show_tuner: bool,
    pub tuner_page: usize,
    pub tuner_selected: usize,

    // Page 1: Compute & Memory
    pub current_ngl: i32,
    pub current_ctx: i32,
    pub current_threads: usize,
    pub current_batch: i32,
    pub current_parallel: i32,
    pub flash_attn: bool,
    pub mlock: bool,
    pub no_mmap: bool,
    pub cache_k_idx: usize,
    pub cache_v_idx: usize,

    // Page 2: Context & Speculation
    pub rope_base: i32,
    pub rope_scale: f32,
    pub defrag_thold: f32,
    pub draft_max: i32,
    pub draft_min: i32,
    pub draft_model_idx: usize,

    // Page 3: Orchestration & Security
    pub threads_batch: usize,
    pub ubatch_size: i32,
    pub cont_batching: bool,
    pub ctx_shift: bool,
    pub metrics: bool,
    pub api_key: bool,
    /// Router preset INI the tuner edits; `None` makes the tuner refuse (REQ-SEC-013).
    pub router_ini: Option<String>,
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
    /// Port of Saltnitor's own endpoint; the interrogator goes through it (REQ-TUI-007/AC1).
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
        let mut log_state = ListState::default();
        log_state.select(Some(0));
        let port_status = format!("Port {}: SCANNING...", port);

        let mut console_history = Vec::new();
        if let Ok(content) =
            std::fs::read_to_string(crate::model::interrogate::history_path(&|k| {
                std::env::var(k).ok()
            }))
        {
            for line in content.lines() {
                if !line.trim().is_empty() {
                    console_history.push(line.to_string());
                }
            }
        }
        let history_index = console_history.len();

        Self {
            should_quit: false,
            cpu_name,
            cpu_core_count,
            gpu_name,
            has_nvidia,
            vram_total,
            ram_total,
            host,
            port,
            service_name,
            vram_used: 0.0,
            vram_util: "0%".to_string(),
            ram_used: 0.0,
            cpu_history: vec![0; 100],
            cpu_cores: vec![0.0; 16],
            gpu_measured: false,
            gpu_temp: 0,
            gpu_power: "0W".to_string(),
            gpu_processes: Vec::new(),
            gpu_util: "0%".to_string(),
            gpu_fan: "0%".to_string(),
            gpu_clocks: "0 MHz".to_string(),
            logs: VecDeque::with_capacity(100),
            show_tuner: false,
            tuner_page: 0,
            tuner_selected: 0,
            current_ngl: default_ngl,
            current_ctx: default_ctx,
            current_threads: cpu_core_count.saturating_sub(1).max(1),
            current_batch: 512,
            current_parallel: 1,
            flash_attn: false,
            mlock: false,
            no_mmap: false,
            cache_k_idx: 0,
            cache_v_idx: 0,
            rope_base: 10000,
            rope_scale: 1.0,
            defrag_thold: -1.0,
            draft_max: 16,
            draft_min: 5,
            threads_batch: cpu_core_count,
            ubatch_size: 128,
            cont_batching: true,
            ctx_shift: true,
            metrics: false,
            api_key: false,
            router_ini: None,
            client_bearer: None,
            infer_bearer: None,
            redactor: crate::proxy::auth::Redactor::default(),
            draft_model_idx: 0,
            console_focused: false,
            console_input:
                r#"{"model": "None", "messages": [{"role": "user", "content": "ping"}]}"#
                    .to_string(),
            console_cursor: 69,
            console_history,
            history_index,
            last_api_result: "Ready. Press 'i' to focus console, Enter to fire.".to_string(),
            last_ttft: 0,
            last_metrics: crate::model::interrogate::Metrics::default(),
            control_port: 8765,

            // --- Bottom Deck State ---
            bottom_tab_mode: 0,
            hot_swap_state: ListState::default(),
            available_models: Vec::new(),
            active_model: "None".to_string(),
            last_error: None,

            port_status,
            log_state,
            auto_scroll: true,
            show_help: false,
            is_searching: false,
            search_query: String::new(),
            swap_used: 0.0,
            swap_total: 1.0,
            sys_processes: Vec::new(),
            users: HashMap::new(),
            pending_kill: None,
            confirm_line: None,
            term_grace_ms: crate::config::ProcessCfg::default().term_grace_ms,
            sys_uptime: 0,
            gpu_proc_state: ListState::default(),
            sys_proc_state: ListState::default(),
            gpu_selected_pid: None,
            sys_selected_pid: None,
            show_gpu_inspector: false,
            show_sys_inspector: false,
        }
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

    /// Replace the process rows from one poll and keep the list cursors inside them.
    pub fn set_processes(&mut self, processes: &[ProcessInfo], users: HashMap<u32, String>) {
        if !users.is_empty() {
            self.users = users;
        }
        self.gpu_processes = process::gpu_rows(processes);
        self.sys_processes = process::ram_rows(processes);
        refind(
            &mut self.gpu_proc_state,
            &mut self.gpu_selected_pid,
            &self.gpu_processes,
        );
        refind(
            &mut self.sys_proc_state,
            &mut self.sys_selected_pid,
            &self.sys_processes,
        );
    }

    /// Move a process-list cursor (wrapping) and remember which PID it now rests on.
    pub fn move_proc_cursor(&mut self, pane: ProcPane, forward: bool) {
        let (state, pid, rows) = match pane {
            ProcPane::Gpu => (
                &mut self.gpu_proc_state,
                &mut self.gpu_selected_pid,
                &self.gpu_processes,
            ),
            ProcPane::Sys => (
                &mut self.sys_proc_state,
                &mut self.sys_selected_pid,
                &self.sys_processes,
            ),
        };
        let last = rows.len().saturating_sub(1);
        let next = match state.selected() {
            Some(i) if forward => {
                if i >= last {
                    0
                } else {
                    i + 1
                }
            }
            Some(0) => last,
            Some(i) => i - 1,
            None => 0,
        };
        *pid = rows.get(next).map(|r| r.pid);
        state.select(pid.map(|_| next));
    }

    /// The current row of the PID the operator selected; `None` when nothing is selected or the
    /// PID has left the list.
    pub fn selected_proc(&self, pane: ProcPane) -> Option<&ProcessInfo> {
        let (pid, rows) = match pane {
            ProcPane::Gpu => (self.gpu_selected_pid?, &self.gpu_processes),
            ProcPane::Sys => (self.sys_selected_pid?, &self.sys_processes),
        };
        rows.iter().find(|r| r.pid == pid)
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
            "--- SALTNITOR CRASH DUMP [{}] ---\n\nTARGET MODEL: {}\nVRAM USAGE:   {:.2} / {:.2} GB\nRAM USAGE:    {:.2} / {:.2} GB\nGPU TEMP:     {} C\nGPU POWER:    {}\nCPU LOAD:     {}%\n\n--- RECENT LOGS ---\n",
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

/// After a poll, move the cursor to where the selected PID now sits. A PID that vanished clears
/// the selection instead of landing on whichever row took its index.
fn refind(state: &mut ListState, selected: &mut Option<u32>, rows: &[ProcessInfo]) {
    let Some(pid) = *selected else {
        state.select(None);
        return;
    };
    match rows.iter().position(|r| r.pid == pid) {
        Some(i) => state.select(Some(i)),
        None => {
            *selected = None;
            state.select(None);
        }
    }
}
