//! What the daemon tells its clients on `/admin/events` (REQ-DMN-004/AC1). One `WireEvent` per
//! SSE message; the SSE event name is `kind`.
use super::state::DaemonState;
use super::tasks::TaskStatus;
use crate::events::Event;
use crate::process::ProcessInfo;
use crate::telemetry::gpu::GpuSample;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// One hardware poll, as `Event::HardwareUpdate` carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HwSample {
    pub ram_used: f64,
    pub cpu_load: u64,
    pub gpu: Option<GpuSample>,
    pub cpu_cores: Vec<f32>,
    pub swap_used: f64,
    pub swap_total: f64,
    pub processes: Vec<ProcessInfo>,
    pub users: HashMap<u32, String>,
    pub sys_uptime: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireEvent {
    Telemetry(HwSample),
    Log {
        line: String,
    },
    State {
        from: DaemonState,
        to: DaemonState,
    },
    Models {
        ids: Vec<String>,
    },
    PortAudit {
        text: String,
    },
    ActiveModel {
        /// `None`: no model is resident.
        profile: Option<String>,
    },
    Error {
        source: String,
        message: String,
    },
    Task(TaskStatusWire),
    /// This client fell behind and `dropped` events were skipped (REQ-DMN-004/AC2).
    Lagged {
        dropped: u64,
    },
}

/// `TaskStatus` on the wire (owned strings, deserializable).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStatusWire {
    pub name: String,
    pub state: String,
    pub restarts: u32,
    pub last_error: Option<String>,
}

impl From<&TaskStatus> for TaskStatusWire {
    fn from(t: &TaskStatus) -> Self {
        let state = serde_json::to_value(t.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        TaskStatusWire {
            name: t.name.clone(),
            state,
            restarts: t.restarts,
            last_error: t.last_error.clone(),
        }
    }
}

impl WireEvent {
    /// The SSE event name.
    pub fn kind(&self) -> &'static str {
        match self {
            WireEvent::Telemetry(_) => "telemetry",
            WireEvent::Log { .. } => "log",
            WireEvent::State { .. } => "state",
            WireEvent::Models { .. } => "models",
            WireEvent::PortAudit { .. } => "port_audit",
            WireEvent::ActiveModel { .. } => "active_model",
            WireEvent::Error { .. } => "error",
            WireEvent::Task(_) => "task",
            WireEvent::Lagged { .. } => "lagged",
        }
    }

    /// The daemon-side mapping of a producer event. Client-only events (keys, ticks, the
    /// interrogator's own stream) and daemon bookkeeping have no wire form.
    pub fn from_event(ev: &Event) -> Option<WireEvent> {
        Some(match ev {
            Event::HardwareUpdate {
                ram_used,
                cpu_load,
                gpu,
                cpu_cores,
                swap_used,
                swap_total,
                processes,
                users,
                sys_uptime,
            } => WireEvent::Telemetry(HwSample {
                ram_used: *ram_used,
                cpu_load: *cpu_load,
                gpu: gpu.clone(),
                cpu_cores: cpu_cores.clone(),
                swap_used: *swap_used,
                swap_total: *swap_total,
                processes: processes.clone(),
                users: users.clone(),
                sys_uptime: *sys_uptime,
            }),
            Event::LogLine(line) => WireEvent::Log { line: line.clone() },
            Event::ModelsFetched(ids) => WireEvent::Models { ids: ids.clone() },
            Event::PortAudit(text) => WireEvent::PortAudit { text: text.clone() },
            Event::ActiveModelSet(p) => WireEvent::ActiveModel {
                profile: Some(p.clone()),
            },
            Event::ActiveModelCleared => WireEvent::ActiveModel { profile: None },
            Event::Error { source, message } => WireEvent::Error {
                source: source.clone(),
                message: message.clone(),
            },
            Event::Key(_)
            | Event::Tick
            | Event::ApiStreamStart { .. }
            | Event::ApiStreamChunk(_)
            | Event::ApiStreamEnd { .. }
            | Event::TaskFailed { .. }
            | Event::LoadStarted { .. }
            | Event::LoadFinished { .. }
            | Event::Offline(_)
            | Event::Online(_)
            | Event::Requests { .. }
            | Event::PromptStopped { .. }
            | Event::StartupResidency(_)
            | Event::View(_) => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// Verifies: REQ-DMN-004/AC1
    #[test]
    fn producer_events_map_to_wire_events_and_round_trip() {
        let hw = Event::HardwareUpdate {
            ram_used: 12.5,
            cpu_load: 40,
            gpu: None,
            cpu_cores: vec![1.0, 2.0],
            swap_used: 0.0,
            swap_total: 8.0,
            processes: vec![],
            users: HashMap::new(),
            sys_uptime: 99,
        };
        let w = WireEvent::from_event(&hw).unwrap();
        assert_eq!(w.kind(), "telemetry");
        let json = serde_json::to_string(&w).unwrap();
        assert!(json.contains("\"kind\":\"telemetry\""), "{json}");
        assert_eq!(serde_json::from_str::<WireEvent>(&json).unwrap(), w);

        let w = WireEvent::from_event(&Event::LogLine("hi".into())).unwrap();
        assert_eq!(w, WireEvent::Log { line: "hi".into() });
        assert!(WireEvent::from_event(&Event::Tick).is_none());
    }
}
