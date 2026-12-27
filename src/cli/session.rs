//! What every daemon command shares: find the daemon, map failures to exit codes
//! (REQ-CLI-003), print JSON only with `--json` (REQ-CLI-002).
use super::output::{Exit, out, outln, report};
use crate::client::{self, Client, ClientError};
use serde_json::Value;
use std::path::Path;

/// Connect as the TUI does (socket, then loopback). `Err` is the exit code, already reported.
pub async fn connect(config: Option<&Path>, json: bool) -> Result<Client, Exit> {
    let loaded = crate::config::load(config, &|k| std::env::var(k).ok()).map_err(|e| {
        report(
            json,
            "CONFIG_INVALID",
            &format!("invalid config (CONFIG_INVALID)\n{e}"),
        );
        Exit::Usage
    })?;
    let port = loaded.config.daemon.port;
    let paths = crate::daemon::paths::RuntimePaths::from_env(&|k| std::env::var(k).ok()).ok();
    match client::connect(paths.as_ref(), port).await {
        Ok((c, _)) => Ok(c),
        Err(e) => Err(fail(&e, json)),
    }
}

/// Like `connect`, but a config file that does not load does not stop the command: the socket
/// is found without it, and the loopback port falls back to the default. Used by
/// `config reload`, whose daemon is the one that judges the file (REQ-CFG-011/AC2).
pub async fn connect_without_valid_config(
    config: Option<&Path>,
    json: bool,
) -> Result<Client, Exit> {
    let env = |k: &str| std::env::var(k).ok();
    let port = crate::config::load(config, &env).map_or(crate::config::DEFAULT_CONTROL_PORT, |l| {
        l.config.daemon.port
    });
    let paths = crate::daemon::paths::RuntimePaths::from_env(&env).ok();
    match client::connect(paths.as_ref(), port).await {
        Ok((c, _)) => Ok(c),
        Err(e) => Err(fail(&e, json)),
    }
}

/// Report a failed call and return its exit code. `OFFLINE` goes to stdout, so scripts and
/// operators reading only stdout see it (REQ-DMN-007/AC2).
pub fn fail(e: &ClientError, json: bool) -> Exit {
    // a lost answer exits as its cause does
    let cause = match e {
        ClientError::Unknown { cause, .. } => cause,
        e => e,
    };
    let (code, label) = match cause {
        ClientError::Offline(_) | ClientError::NoAnswer { .. } => (Exit::Offline, "OFFLINE"),
        ClientError::Unauthorized(_) => (Exit::Unauthorized, "UNAUTHORIZED"),
        ClientError::Rejected { code, .. } => {
            (Exit::Rejected, code.as_deref().unwrap_or("REJECTED"))
        }
        ClientError::Http(..)
        | ClientError::Decode(_)
        | ClientError::BrokenAnswer { .. }
        | ClientError::Unknown { .. } => (Exit::Error, "ERROR"),
    };
    if !json && code == Exit::Offline {
        outln("OFFLINE");
    }
    report(json, label, &e.to_string());
    code
}

/// Print `v` as JSON, or `human(v)` as text.
pub fn emit(v: &Value, json: bool, human: impl Fn(&Value) -> String) -> Exit {
    if json {
        outln(v);
    } else {
        out(&human(v));
    }
    Exit::Ok
}

/// A destructive command without `--yes` (REQ-CLI-004/AC2): refused before connecting.
pub fn needs_yes(what: &str, json: bool) -> Exit {
    let msg = format!("`{what}` is destructive; add --yes to confirm (no prompts)");
    report(json, "USAGE", &msg);
    Exit::Usage
}

/// GET `path` and print it.
pub async fn show(
    config: Option<&Path>,
    json: bool,
    path: &str,
    human: impl Fn(&Value) -> String,
) -> Exit {
    let c = match connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match c.get(path).await {
        Ok(v) => emit(&v, json, human),
        Err(e) => fail(&e, json),
    }
}

/// POST `path` with `body` and print the answer.
pub async fn act(
    config: Option<&Path>,
    json: bool,
    path: &str,
    body: &Value,
    human: impl Fn(&Value) -> String,
) -> Exit {
    let c = match connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match c.post(path, body).await {
        Ok(v) => emit(&v, json, human),
        Err(e) => fail(&e, json),
    }
}
