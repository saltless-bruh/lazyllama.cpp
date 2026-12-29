//! Live reload (REQ-CFG-011): decide what a freshly loaded config means for the running one.
//! The caller loads and validates with the same loader the daemon used at startup; this module
//! only compares. A setting that still uses its startup copy is listed as pending and is not
//! applied. Live today, read from the running config at each use: `security.keys`,
//! `security.require_auth`, `daemon.fallback_profile` (`runtime::channels`), `storage.data_dir`
//! (`storage::records`) and the profile keys in `LIVE_PROFILE_KEYS`. Never pending: the
//! sections that nothing reads, and a changed runtime that is not the active one (the next
//! probe or switch reads it). The daemon knows more than this comparison and corrects the list
//! (`daemon::reload`): which runtime runs and what it was started with, and the mode.

use super::schema_v2::ConfigV2;
use super::schema_v2_defs::{Profile, RuntimeDef};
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

/// Compare `next` with `running`, the config the process started with (REQ-CFG-011/AC2, AC3).
/// Pending is relative to the start: a setting changed back to its start value is no longer
/// pending.
pub fn apply(running: &ConfigV2, next: Result<ConfigV2, ConfigError>) -> ReloadOutcome {
    match next {
        Ok(next) => ReloadOutcome::Applied {
            pending_restart: pending_restart(running, &next),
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

/// The keys of `[runtimes.<id>]` that a running process took at its start.
pub const START_INPUTS: [&str; 3] = ["env", "preset_globals", "capability_overrides"];

/// The `START_INPUTS` of runtime `id` that differ between `held` and `now`, as dotted paths.
pub fn changed_start_inputs(id: &str, held: &RuntimeDef, now: &RuntimeDef) -> Vec<String> {
    let differs = [
        held.env != now.env,
        held.preset_globals != now.preset_globals,
        held.capability_overrides != now.capability_overrides,
    ];
    START_INPUTS
        .iter()
        .zip(differs)
        .filter(|(_, d)| *d)
        .map(|(key, _)| format!("runtimes.{id}.{key}"))
        .collect()
}

/// Settings whose consumers read a copy made at startup. A change under one of these prefixes
/// is pending unless a named rule below already lists it.
const STARTUP_COPIES: &[&str] = &[
    "daemon",
    "upstream",
    "oracle",
    "profiles",
    "helpers",
    "legacy",
    "security.control_token_env",
    "security.control_token_file",
    "security.client_key_env",
];

/// Profile keys that a reload applies at once: `serve`, `est_vram_gb` and `est_ram_gb` (the
/// proxy catalog is swapped, and `GET /admin/profiles` reads the running config),
/// `description` (read by `daemon::profile_admin`) and `tags` (nothing reads it).
const LIVE_PROFILE_KEYS: &[&str] = &["serve", "est_vram_gb", "est_ram_gb", "description", "tags"];

/// Dotted paths of every leaf that differs; arrays and scalars compare whole.
fn changed_paths(
    old: &serde_json::Value,
    new: &serde_json::Value,
    at: &str,
    out: &mut Vec<String>,
) {
    use serde_json::Value::{Null, Object};
    match (old, new) {
        (Object(a), Object(b)) => {
            let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            for k in keys {
                let path = if at.is_empty() {
                    k.clone()
                } else {
                    format!("{at}.{k}")
                };
                changed_paths(
                    a.get(k).unwrap_or(&Null),
                    b.get(k).unwrap_or(&Null),
                    &path,
                    out,
                );
            }
        }
        _ if old != new => out.push(at.to_string()),
        _ => {}
    }
}

/// What of profile `id` differs between the values that a process holds and the configured
/// ones, as dotted paths; a profile that one side does not have is `profiles.<id>`. The keys that
/// a reload applies at once are not listed.
pub fn changed_profile(id: &str, held: Option<&Profile>, now: Option<&Profile>) -> Vec<String> {
    let at = format!("profiles.{id}");
    let (Some(held), Some(now)) = (held, now) else {
        return if held.is_some() || now.is_some() {
            vec![at]
        } else {
            Vec::new()
        };
    };
    let value = |p| serde_json::to_value(p).unwrap_or_default();
    let mut out = Vec::new();
    changed_paths(&value(held), &value(now), &at, &mut out);
    out.retain(|path| {
        let key = path.strip_prefix(&at).and_then(|k| k.split('.').nth(1));
        !key.is_some_and(|k| LIVE_PROFILE_KEYS.contains(&k))
    });
    out
}

/// Named rules first: `daemon.port`, `upstream.port`, the active runtime's `server`, `env`,
/// `preset_globals` and `capability_overrides`, a helper's `port` and `model`, and a new runtime.
/// Then any other change to a startup copy, which holds every other key of a helper.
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
            out.extend(changed_start_inputs(a, ra, rb));
        }
        (None, None) => {}
        _ => out.push("daemon.default_runtime".to_string()),
    }
    out.extend(
        new.runtimes
            .keys()
            .filter(|id| !old.runtimes.contains_key(*id))
            .map(|id| format!("runtimes.{id}")),
    );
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
    let (a, b) = (
        serde_json::to_value(old).unwrap_or_default(),
        serde_json::to_value(new).unwrap_or_default(),
    );
    let mut all = Vec::new();
    changed_paths(&a, &b, "", &mut all);
    let startup_copy = |p: &String| {
        STARTUP_COPIES
            .iter()
            .any(|c| p == c || p.starts_with(&format!("{c}.")))
    };
    let live = |p: &String| {
        p == "daemon.fallback_profile"
            || p.strip_prefix("profiles.")
                .and_then(|rest| rest.rsplit_once('.'))
                .is_some_and(|(id, key)| {
                    old.profiles.contains_key(id)
                        && new.profiles.contains_key(id)
                        && LIVE_PROFILE_KEYS.contains(&key)
                })
    };
    let unlisted: Vec<String> = all
        .into_iter()
        .filter(|p| startup_copy(p) && !live(p) && !out.contains(p))
        .collect();
    out.extend(unlisted);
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

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn every_startup_copy_that_changed_is_pending_and_live_settings_are_not() {
        let new = BASE.replacen(
            "[daemon]",
            "[daemon]\nmax_body_bytes = 5\nallow_query_token = true",
            1,
        ) + "[oracle]\nreserve_vram_gb = 2.0\n[security]\ncontrol_token_env = \"T\"\nrequire_auth = false\n[[security.keys]]\nlabel = \"k\"\nscope = \"inference\"\nenv = \"K\"\n[profiles.p]\nruntime = \"main\"\nmodel = \"/m/p.gguf\"\n[storage]\ndata_dir = \"/d\"\n";
        assert_eq!(
            pending(&new),
            [
                "daemon.allow_query_token",
                "daemon.max_body_bytes",
                "oracle.reserve_vram_gb",
                "profiles.p",
                "security.control_token_env"
            ]
        );
    }

    fn pending_between(old: &str, new: &str) -> Vec<String> {
        match apply(&cfg(old), Ok(cfg(new))) {
            ReloadOutcome::Applied { pending_restart } => pending_restart,
            other => panic!("{other:?}"),
        }
    }

    const PROFILE: &str = "[profiles.p]\nruntime = \"main\"\nmodel = \"/m/p.gguf\"\n";

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn a_setting_that_a_reload_applies_at_once_is_not_pending() {
        let old = format!("{BASE}{PROFILE}");
        let live = format!(
            "{}{PROFILE}est_vram_gb = 3.0\nest_ram_gb = 2.0\ndescription = \"d\"\ntags = [\"t\"]\nserve = false\n",
            BASE.replace("[daemon]", "[daemon]\nfallback_profile = \"p\"")
        );
        assert_eq!(pending_between(&old, &live), Vec::<String>::new());
        let waits = format!("{old}ctx_size = 1024\n");
        assert_eq!(pending_between(&old, &waits), ["profiles.p.ctx_size"]);
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn preset_globals_and_overrides_of_the_active_runtime_are_pending() {
        let with = |server: &str| {
            BASE.replacen(
                server,
                &format!("{server}\npreset_globals = {{ threads = \"3\" }}\ncapability_overrides = {{ rerank = true }}"),
                1,
            )
        };
        assert_eq!(
            pending(&with("server = \"/x/a\"")),
            [
                "runtimes.main.preset_globals",
                "runtimes.main.capability_overrides"
            ]
        );
        assert!(pending(&with("server = \"/x/o\"")).is_empty(), "not active");
    }

    /// Verifies: REQ-CFG-011/AC3
    #[test]
    fn a_new_runtime_is_pending_whatever_its_id() {
        for id in ["new", "server", "description"] {
            let new = format!("{BASE}[runtimes.{id}]\ntype = \"llama.cpp\"\nserver = \"/x/n\"\n");
            assert_eq!(pending(&new), [format!("runtimes.{id}")]);
        }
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
