//! What every daemon command shares: find the daemon, map failures to exit codes
//! (REQ-CLI-003), print JSON only with `--json` (REQ-CLI-002).
use super::output::Exit;
use crate::client::{self, Client, ClientError};
use serde_json::Value;
use std::path::Path;

/// Connect as the TUI does (socket, then loopback). `Err` is the exit code, already reported.
pub async fn connect(config: Option<&Path>, json: bool) -> Result<Client, Exit> {
    let loaded = crate::config::load(config, &|k| std::env::var(k).ok()).map_err(|e| {
        eprintln!("saltnitor: invalid config (CONFIG_INVALID)\n{e}");
        Exit::Usage
    })?;
    let port = loaded.config.control_port.unwrap_or(8765);
    let paths = crate::daemon::paths::RuntimePaths::from_env(&|k| std::env::var(k).ok()).ok();
    match client::connect(paths.as_ref(), port).await {
        Ok((c, _)) => Ok(c),
        Err(e) => Err(fail(&e, json)),
    }
}

/// Report a failed call and return its exit code. `OFFLINE` goes to stdout, so scripts and
/// operators reading only stdout see it (REQ-DMN-007/AC2).
pub fn fail(e: &ClientError, json: bool) -> Exit {
    let (code, label) = match e {
        ClientError::Offline(_) => (Exit::Offline, "OFFLINE"),
        ClientError::Unauthorized(_) => (Exit::Unauthorized, "UNAUTHORIZED"),
        ClientError::Rejected(_) => (Exit::Rejected, "REJECTED"),
        ClientError::Http(..) | ClientError::Decode(_) => (Exit::Error, "ERROR"),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({ "error": label, "message": e.to_string() })
        );
    } else if code == Exit::Offline {
        println!("OFFLINE");
    }
    eprintln!("saltnitor: {e}");
    code
}

/// Print `v` as JSON, or `human(v)` as text.
pub fn emit(v: &Value, json: bool, human: impl Fn(&Value) -> String) -> Exit {
    if json {
        println!("{v}");
    } else {
        print!("{}", human(v));
    }
    Exit::Ok
}

/// A destructive command without `--yes` (REQ-CLI-004/AC2): refused before connecting.
pub fn needs_yes(what: &str) -> Exit {
    eprintln!("saltnitor: `{what}` is destructive; add --yes to confirm (no prompts)");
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
