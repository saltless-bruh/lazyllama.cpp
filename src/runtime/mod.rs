//! The runtime (`llama-server`) and who owns it (REQ-SVC-001): the daemon (managed) or systemd
//! (external). `Backend` drives one kind of runtime, `Instances` holds the main instance and its
//! resident unit, `env` builds the hermetic environment (REQ-RT-001, -020, -021).
pub mod backend;
pub mod board;
pub mod capability;
mod capability_help;
mod capability_probe;
pub mod channels;
pub mod edit_apply;
pub mod env;
pub mod external;
pub(crate) mod extra_args;
pub mod facts;
pub mod fingerprint;
mod fingerprint_git;
/// The fork's capability mappings. The module has this name so that the fork's own name is
/// written only for its file (INV-11).
#[path = "codacus.rs"] // invariants: allow fork-literal — a module needs its file name
pub(crate) mod fork_caps;
pub mod guard;
pub mod health;
pub mod helper_board;
pub mod helper_instances;
mod helper_launch;
mod helper_prepare;
mod helper_tree;
pub mod instances;
pub mod launch;
mod lifecycle;
pub mod llama_cpp;
mod load;
pub mod logs;
mod monitor;
mod on_request;
pub mod pinned;
mod plan;
pub mod preset;
mod preset_listing;
pub mod process;
mod reconcile;
mod reload_model;
mod resident;
pub mod resolved;
mod restore;
pub mod router;
pub mod scratch;
pub mod smoke;
mod spawn;
pub mod stop_mark;
pub mod switch;
pub(crate) mod switch_group;
pub mod switch_target;
pub mod tuner_controls;
mod unit_env;
pub mod validate;
mod validation_prepare;
pub mod validation_run;
mod worker_watch;

pub use launch::router_args;
pub use lifecycle::{ManagedCfg, Runtime};

use crate::config::{ConfigV2, ProcessMode};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Managed { binary: PathBuf },
    External { unit: String },
}

/// Managed only when `llama_server` is set and the mode is not forced to external; the second
/// value is the start-up log line saying why (REQ-SVC-001/AC2).
pub fn effective_mode(cfg: &ConfigV2, unit: &str) -> (Mode, String) {
    match (
        cfg.default_runtime().map(|(_, r)| &r.server),
        cfg.daemon.runtime_process_mode,
    ) {
        (Some(_), Some(ProcessMode::External)) => (
            Mode::External { unit: unit.into() },
            format!(
                "runtime: external mode (runtime_process_mode = \"external\"); systemd unit {unit} owns llama-server"
            ),
        ),
        (Some(bin), _) => (
            Mode::Managed {
                binary: bin.clone(),
            },
            format!("runtime: managed mode; the daemon starts {}", bin.display()),
        ),
        (None, asked) => {
            let why = if asked == Some(ProcessMode::External) {
                "external mode (runtime_process_mode = \"external\")"
            } else if cfg.runtimes.is_empty() {
                "external mode (no llama_server in the config)"
            } else {
                external::NO_DEFAULT
            };
            (
                Mode::External { unit: unit.into() },
                format!("runtime: {why}; systemd unit {unit} owns llama-server"),
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EmergencyReport {
    pub mode: &'static str,
    pub stopped: bool,
    pub error: Option<String>,
    /// `null` when VRAM could not be read (INV-18).
    pub vram_before_mb: Option<f64>,
    pub vram_after_mb: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-SVC-001/AC1, REQ-SVC-001/AC2
    #[test]
    fn effective_mode_follows_llama_server() {
        let mut c = ConfigV2::default();
        assert!(matches!(effective_mode(&c, "u").0, Mode::External { .. }));
        assert!(effective_mode(&c, "u").1.contains("no llama_server"));
        c.runtimes.insert(
            "default".into(),
            crate::config::RuntimeDef {
                kind: "llama.cpp".into(),
                server: PathBuf::from("/opt/llama-server"),
                bench: None,
                moe_trace: None,
                root: None,
                branch: None,
                repository: None,
                env: Default::default(),
                capability_overrides: Default::default(),
                channel: crate::config::Channel::Stable,
                previous: None,
                preset_globals: Default::default(),
            },
        );
        assert_eq!(
            effective_mode(&c, "u").0,
            Mode::Managed {
                binary: PathBuf::from("/opt/llama-server")
            }
        );
        c.daemon.runtime_process_mode = Some(ProcessMode::External);
        assert!(matches!(effective_mode(&c, "u").0, Mode::External { .. }));
    }

    /// Verifies: REQ-SVC-001/AC2
    ///
    /// The start-up line names the real cause.
    #[test]
    fn the_mode_reason_is_true_in_each_external_case() {
        let mut c = ConfigV2::default();
        c.daemon.runtime_process_mode = Some(ProcessMode::External);
        let why = effective_mode(&c, "u").1;
        assert!(why.contains("runtime_process_mode = \"external\""), "{why}");
        for id in ["a", "b"] {
            let def = crate::config::RuntimeDef {
                kind: "llama.cpp".into(),
                server: PathBuf::from("/opt/llama-server"),
                bench: None,
                moe_trace: None,
                root: None,
                branch: None,
                repository: None,
                env: Default::default(),
                capability_overrides: Default::default(),
                channel: crate::config::Channel::Stable,
                previous: None,
                preset_globals: Default::default(),
            };
            c.runtimes.insert(id.into(), def);
        }
        let why = effective_mode(&c, "u").1;
        assert!(why.contains("runtime_process_mode = \"external\""), "{why}");
        assert!(!why.contains("no llama_server"), "{why}");
        c.daemon.runtime_process_mode = None;
        let (mode, why) = effective_mode(&c, "u");
        assert!(matches!(mode, Mode::External { .. }), "{why}");
        assert!(why.contains("no daemon.default_runtime"), "{why}");
        assert!(!why.contains("no llama_server"), "{why}");
    }
}
