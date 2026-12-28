//! Daemon state shared by every task (`Shared`), the event hub that feeds it, and `/v1/status`
//! built from it (REQ-PRX-015/AC1).
use super::runtime_identity::RuntimeIdentity;
use super::state::{DaemonState, Input, next};
use super::tasks::TaskRegistry;
use super::wire::{HwSample, TaskStatusWire, WireEvent};
use crate::events::{Event, LoadOutcome};
use crate::proxy::StatusSource;
use crate::runtime::external::{External, ExternalReport, report};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::{broadcast, mpsc};

/// Events buffered per `/admin/events` subscriber before it is told `lagged`. About ten
/// seconds of a busy daemon (telemetry 1 Hz, log bursts); a slower client loses events, never
/// the daemon's time (REQ-DMN-004/AC2).
pub const EVENT_CAPACITY: usize = 1024;
/// Daemon log lines kept for a client that attaches late (`/admin/session`).
pub const RECENT_LOG_LINES: usize = 500;

/// How the configured runtime is run (REQ-SVC-001).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeModeName {
    Managed,
    External,
}

impl RuntimeModeName {
    pub fn as_str(self) -> &'static str {
        match self {
            RuntimeModeName::Managed => "managed",
            RuntimeModeName::External => "external",
        }
    }
}

/// Host facts read once at start (they do not change while the daemon runs).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HostFacts {
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub ram_total_gb: f64,
    pub gpu_name: String,
    pub vram_total_gb: f64,
    pub has_nvidia: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Resident {
    pub profile: Option<String>,
    pub since: Option<String>,
}

pub struct Shared {
    state: Mutex<DaemonState>,
    pub hw: RwLock<Option<HwSample>>,
    pub resident: RwLock<Resident>,
    pub tasks: TaskRegistry,
    pub events: broadcast::Sender<WireEvent>,
    logs: Mutex<VecDeque<String>>,
    pub host: HostFacts,
    pub mode: RuntimeModeName,
    pub runtime_health: RwLock<Option<String>>,
    pub startup_residency: RwLock<&'static str>,
    startup_residency_reason: RwLock<Option<String>>,
    /// Set when shutdown begins: listener ends are expected then, not failures.
    pub stopping: std::sync::atomic::AtomicBool,
    pub changes: super::detached::Changes,
    /// Config revision, pending restarts and the last reload error (REQ-CFG-011).
    pub config: super::reload::ConfigStatus,
    /// What each probed runtime can do, for the availability of its profiles.
    pub capabilities: crate::runtime::board::CapabilityBoard,
    /// Set once at start in external mode: what this mode does not offer (REQ-RT-019/AC2).
    external: std::sync::OnceLock<ExternalReport>,
    /// Which runtime `/v1/status` describes.
    pub identity: RuntimeIdentity,
    pub helpers: crate::runtime::helper_board::HelperBoard,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    pub fn new(host: HostFacts, mode: RuntimeModeName) -> Arc<Shared> {
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        Arc::new(Shared {
            state: Mutex::new(DaemonState::Starting),
            hw: RwLock::new(None),
            resident: RwLock::new(Resident::default()),
            tasks: TaskRegistry::default(),
            events,
            logs: Mutex::new(VecDeque::with_capacity(RECENT_LOG_LINES)),
            host,
            mode,
            runtime_health: RwLock::new(None),
            startup_residency: RwLock::new("on_first_request"),
            startup_residency_reason: RwLock::new(None),
            stopping: std::sync::atomic::AtomicBool::new(false),
            changes: Default::default(),
            config: super::reload::ConfigStatus::default(),
            capabilities: crate::runtime::board::CapabilityBoard::default(),
            external: std::sync::OnceLock::new(),
            identity: RuntimeIdentity::default(),
            helpers: Default::default(),
        })
    }

    /// External mode: what it does not offer, and the binary that status describes.
    pub fn enter_external(&self, probe: Arc<External>) {
        // ignored: the mode is decided once per daemon, so there is no second report
        let _ = self.external.set(report(&probe.config()));
        self.identity.follow(probe);
    }

    pub fn state(&self) -> DaemonState {
        *lock(&self.state)
    }

    /// Apply `input`; a legal change is broadcast, an illegal one is logged and ignored.
    pub fn apply(&self, input: Input) -> DaemonState {
        let mut s = lock(&self.state);
        match next(*s, input) {
            Ok(to) => {
                let from = *s;
                *s = to;
                drop(s);
                self.log(format!("daemon: state {from:?} -> {to:?}"));
                self.broadcast(WireEvent::State { from, to });
                to
            }
            Err(e) => {
                let current = *s;
                drop(s);
                self.log(format!("daemon: {e}"));
                current
            }
        }
    }

    /// Record a daemon log line (stdout for journald, recent buffer, event stream).
    pub fn log(&self, line: String) {
        tracing::info!("{line}");
        self.remember(line.clone());
        self.broadcast(WireEvent::Log { line });
    }

    fn remember(&self, line: String) {
        let mut l = lock(&self.logs);
        if l.len() == RECENT_LOG_LINES {
            l.pop_front();
        }
        l.push_back(line);
    }

    /// Record how the startup preload ended (REQ-DMN-012/AC2).
    pub fn set_residency(&self, r: Result<(), String>) {
        let (state, reason) = match r {
            Ok(()) => ("preloaded", None),
            Err(e) => ("preload_failed", Some(e)),
        };
        if let Some(why) = &reason {
            self.log(format!("daemon: startup preload failed: {why}"));
        }
        *self
            .startup_residency
            .write()
            .unwrap_or_else(|p| p.into_inner()) = state;
        *self
            .startup_residency_reason
            .write()
            .unwrap_or_else(|p| p.into_inner()) = reason;
    }

    fn residency(&self) -> (&'static str, Option<String>) {
        let state = *self
            .startup_residency
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let reason = self
            .startup_residency_reason
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        (state, reason)
    }

    pub fn recent_logs(&self) -> Vec<String> {
        lock(&self.logs).iter().cloned().collect()
    }

    fn broadcast(&self, w: WireEvent) {
        // ignored: Err only means no client is subscribed right now
        let _ = self.events.send(w);
    }

    /// Fold one producer event into daemon state and pass it on to subscribers.
    pub fn absorb(&self, ev: Event) {
        match &ev {
            Event::HardwareUpdate { .. } => {
                if let Some(WireEvent::Telemetry(hw)) = WireEvent::from_event(&ev) {
                    *self.hw.write().unwrap_or_else(|p| p.into_inner()) = Some(hw);
                }
            }
            Event::LogLine(line) => self.remember(line.clone()),
            Event::ActiveModelSet(p) => {
                let mut r = self.resident.write().unwrap_or_else(|p| p.into_inner());
                r.profile = Some(p.clone());
                r.since = Some(jiff::Timestamp::now().to_string());
            }
            Event::StartupResidency(r) => self.set_residency(r.clone()),
            Event::LoadStarted { .. } => {
                // After an OOM, the next load is the fallback (Appendix E: OOM_RECOVERY → MODEL_LOADING).
                self.apply(if self.state() == DaemonState::OomRecovery {
                    Input::LoadRetry
                } else {
                    Input::LoadBegin
                });
            }
            Event::LoadFinished { outcome, .. } => {
                self.apply(match outcome {
                    LoadOutcome::Ok => Input::LoadOk,
                    LoadOutcome::Oom => Input::LoadOom,
                    LoadOutcome::Failed(_) => Input::LoadFailed,
                });
            }
            Event::TaskFailed { .. } if self.stopping.load(std::sync::atomic::Ordering::SeqCst) => {
            }
            Event::TaskFailed {
                name,
                error,
                restartable,
            } => {
                self.log(format!(
                    "daemon: task {name} failed: {error}{}",
                    if *restartable { " (restarting)" } else { "" }
                ));
                if let Some(t) = self.tasks.snapshot().iter().find(|t| &t.name == name) {
                    self.broadcast(WireEvent::Task(TaskStatusWire::from(t)));
                }
                if !restartable {
                    self.apply(Input::Degrade);
                }
            }
            Event::Error { source, message } => {
                self.remember(format!(">>> ERROR [{source}]: {message}"));
            }
            _ => {}
        }
        if let Some(w) = WireEvent::from_event(&ev) {
            self.broadcast(w);
        }
    }

    fn telemetry(&self) -> Value {
        let hw = self.hw.read().unwrap_or_else(|p| p.into_inner()).clone();
        let gpu = hw.as_ref().and_then(|h| h.gpu.clone());
        let vram_total = self
            .host
            .has_nvidia
            .then_some(self.host.vram_total_gb * 1024.0);
        json!({
            "vram_used_mb": gpu.as_ref().map(|g| (g.vram_used_gb * 1024.0).round()),
            "vram_total_mb": vram_total.map(f64::round),
            "ram_used_gb": hw.as_ref().map(|h| h.ram_used),
            "ram_total_gb": self.host.ram_total_gb,
            "gpu_util_pct": gpu.as_ref().and_then(|g| g.util.trim().parse::<f64>().ok()),
        })
    }
}

impl StatusSource for Shared {
    fn helpers(&self) -> Option<&crate::runtime::helper_board::HelperBoard> {
        Some(&self.helpers)
    }

    fn status_fields(&self) -> Map<String, Value> {
        // Residency first: its writer sets the resident profile before it (REQ-DMN-012/AC1),
        // so an answer that says "preloaded" also names the profile.
        let (residency, residency_reason) = self.residency();
        let resident = self
            .resident
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let health = self
            .runtime_health
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let tasks: Vec<Value> = self
            .tasks
            .snapshot()
            .iter()
            .map(|t| serde_json::to_value(t).unwrap_or_default())
            .collect();
        let v = json!({
            "daemon_state": self.state(),
            "version": env!("CARGO_PKG_VERSION"),
            "api_version": "1",
            "runtime": self.identity.status(self.mode.as_str(), health),
            "resident": {
                "profile": resident.profile,
                "unit_state": null,
                "since": resident.since,
            },
            "telemetry": self.telemetry(),
            "startup_residency": residency,
            "startup_residency_reason": residency_reason,
            "tasks": tasks,
            "config": self.config.snapshot(&self.identity, &self.helpers),
        });
        let mut m = match v {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        // managed mode: a measured "none"
        let external = self.external.get();
        let features = external.map_or(&[][..], |e| &e.unavailable_features);
        m.insert("unavailable_features".into(), json!(features));
        m.extend(external.map(|e| ("helpers".into(), json!(e.helpers))));
        m.extend(self.helpers.status_field());
        let fallback = self.config.fallback_warning();
        m.extend(fallback.map(|w| ("fallback_warning".into(), w)));
        m
    }
}

/// Consume producer events for the daemon's lifetime.
pub async fn hub(shared: Arc<Shared>, mut rx: mpsc::Receiver<Event>) {
    while let Some(ev) = rx.recv().await {
        shared.absorb(ev);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn host() -> HostFacts {
        HostFacts {
            cpu_name: "cpu".into(),
            cpu_cores: 8,
            ram_total_gb: 32.0,
            gpu_name: "none".into(),
            vram_total_gb: 0.0,
            has_nvidia: false,
        }
    }

    /// Verifies: REQ-DMN-007/AC1
    #[test]
    fn load_events_drive_daemon_state() {
        let s = Shared::new(host(), RuntimeModeName::External);
        s.apply(Input::Started);
        s.absorb(Event::LoadStarted {
            profile: "A".into(),
        });
        assert_eq!(s.state(), DaemonState::ModelLoading);
        s.absorb(Event::LoadFinished {
            profile: "A".into(),
            outcome: LoadOutcome::Oom,
        });
        assert_eq!(s.state(), DaemonState::OomRecovery);
    }

    /// Verifies: REQ-DMN-007/AC1
    #[test]
    fn a_load_after_an_oom_returns_to_ready() {
        let s = Shared::new(host(), RuntimeModeName::External);
        s.apply(Input::Started);
        s.absorb(Event::LoadStarted {
            profile: "A".into(),
        });
        s.absorb(Event::LoadFinished {
            profile: "A".into(),
            outcome: LoadOutcome::Oom,
        });
        assert_eq!(s.state(), DaemonState::OomRecovery);
        s.absorb(Event::LoadStarted {
            profile: "B".into(),
        });
        assert_eq!(
            s.state(),
            DaemonState::ModelLoading,
            "the next load is the OOM fallback"
        );
        s.absorb(Event::LoadFinished {
            profile: "B".into(),
            outcome: LoadOutcome::Ok,
        });
        assert_eq!(s.state(), DaemonState::Ready);
    }

    /// Verifies: REQ-PRX-015/AC1
    #[test]
    fn unknown_telemetry_is_null_not_zero() {
        let s = Shared::new(host(), RuntimeModeName::External);
        let f = s.status_fields();
        assert!(f["telemetry"]["vram_total_mb"].is_null());
        assert!(f["telemetry"]["vram_used_mb"].is_null());
        assert!(f["telemetry"]["ram_used_gb"].is_null());
    }
}
