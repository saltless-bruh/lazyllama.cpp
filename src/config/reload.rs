//! Live reload (REQ-CFG-011): decide what a freshly loaded config means for the running one.
//! The caller loads and validates with the same loader the daemon used at startup; this module
//! only compares. Settings that need a restart are listed as pending and are never applied
//! live by this task.

use super::schema_v2::ConfigV2;
use super::schema_v2_defs::RuntimeDef;
use super::validation::ConfigError;

/// The result of a reload attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum ReloadOutcome {
    /// The new config replaces the running one. `pending_restart` names the changed settings
    /// that only a restart applies.
    Applied { pending_restart: Vec<String> },
    /// The new config is invalid: the running config stays and `error` says why.
    Rejected { error: String },
}

/// Compare `next` with the `current` config (REQ-CFG-011/AC2, AC3).
pub fn apply(current: &ConfigV2, next: Result<ConfigV2, ConfigError>) -> ReloadOutcome {
    match next {
        Ok(next) => ReloadOutcome::Applied {
            pending_restart: pending_restart(current, &next),
        },
        Err(e) => ReloadOutcome::Rejected {
            error: e.to_string(),
        },
    }
}

/// The active runtime: `daemon.default_runtime`, else the only runtime when there is one.
fn active(cfg: &ConfigV2) -> Option<(&str, &RuntimeDef)> {
    let id = match &cfg.daemon.default_runtime {
        Some(id) => id.as_str(),
        None if cfg.runtimes.len() == 1 => cfg.runtimes.keys().next()?.as_str(),
        None => return None,
    };
    cfg.runtimes.get(id).map(|r| (id, r))
}

/// Changes to `daemon.port`, `upstream.port`, the active runtime's `server` and `env`, and a
/// helper's `port` and `model`, in that order.
fn pending_restart(old: &ConfigV2, new: &ConfigV2) -> Vec<String> {
    let mut out = Vec::new();
    if old.daemon.port != new.daemon.port {
        out.push("daemon.port".to_string());
    }
    if old.upstream.port != new.upstream.port {
        out.push("upstream.port".to_string());
    }
    match (active(old), active(new)) {
        (Some((a, ra)), Some((b, rb))) if a == b => {
            if ra.server != rb.server {
                out.push(format!("runtimes.{a}.server"));
            }
            if ra.env != rb.env {
                out.push(format!("runtimes.{a}.env"));
            }
        }
        (None, None) => {}
        _ => out.push("daemon.default_runtime".to_string()),
    }
    for (id, h) in &old.helpers {
        match new.helpers.get(id) {
            Some(n) => {
                if h.port != n.port {
                    out.push(format!("helpers.{id}.port"));
                }
                if h.model != n.model {
                    out.push(format!("helpers.{id}.model"));
                }
            }
            None => out.push(format!("helpers.{id}")),
        }
    }
    out.extend(
        new.helpers
            .keys()
            .filter(|id| !old.helpers.contains_key(*id))
            .map(|id| format!("helpers.{id}")),
    );
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use crate::config::parse_v2;
    use std::path::Path;

    const BASE: &str = r#"
schema_version = 2
[daemon]
port = 9001
default_runtime = "main"
[upstream]
port = 9002
[runtimes.main]
type = "llama.cpp"
server = "/x/a"
[runtimes.other]
type = "llama.cpp"
server = "/x/o"
[helpers.embed]
role = "embedding"
runtime = "main"
model = "/m/e.gguf"
port = 9003
"#;

    fn cfg(text: &str) -> ConfigV2 {
        parse_v2(text, Path::new("c.toml"), &|_| None).unwrap()
    }

    fn pending(new: &str) -> Vec<String> {
        match apply(&cfg(BASE), Ok(cfg(new))) {
            ReloadOutcome::Applied { pending_restart } => pending_restart,
            other => panic!("{other:?}"),
        }
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn identical_config_has_nothing_pending() {
        assert!(pending(BASE).is_empty());
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn ports_and_helper_changes_are_pending() {
        let new = BASE
            .replace("port = 9001", "port = 9101")
            .replace("port = 9002", "port = 9102")
            .replace("port = 9003", "port = 9103")
            .replace("/m/e.gguf", "/m/f.gguf");
        assert_eq!(
            pending(&new),
            [
                "daemon.port",
                "upstream.port",
                "helpers.embed.port",
                "helpers.embed.model"
            ]
        );
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn only_the_active_runtime_server_and_env_are_pending() {
        let other = BASE.replace("/x/o", "/x/o2");
        assert!(pending(&other).is_empty(), "a runtime that is not active");
        let active = BASE.replace("/x/a", "/x/a2");
        assert_eq!(pending(&active), ["runtimes.main.server"]);
        let env = BASE.replacen(
            "server = \"/x/a\"",
            "server = \"/x/a\"\nenv = { A = \"1\" }",
            1,
        );
        assert_eq!(pending(&env), ["runtimes.main.env"]);
        let switched = BASE.replace("default_runtime = \"main\"", "default_runtime = \"other\"");
        assert_eq!(pending(&switched), ["daemon.default_runtime"]);
    }

    /// Verifies: REQ-CFG-011/AC2
    #[test]
    fn an_invalid_next_config_is_rejected_with_its_error() {
        let err = parse_v2(
            "schema_version = 2\n[daemon]\nport = \"x\"\n",
            Path::new("c.toml"),
            &|_| None,
        )
        .unwrap_err();
        let ReloadOutcome::Rejected { error } = apply(&cfg(BASE), Err(err)) else {
            panic!("must reject");
        };
        assert!(error.contains("daemon.port"), "{error}");
    }
}
