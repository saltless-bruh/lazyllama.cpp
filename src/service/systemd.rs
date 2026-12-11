//! `sudo -n systemctl <verb> <unit>` for the TUI keys. Every outcome is reported: a spawn
//! failure or non-zero exit becomes an `Event::Error` carrying stderr (REQ-ERR-005/AC1, BD-15).
use crate::events::Event;
use tokio::process::Command;
use tokio::sync::mpsc;

/// Run the verb through `sudo` (`sudo` is a parameter so tests can substitute a stand-in).
pub async fn run(sudo: &str, verb: &str, unit: &str) -> Result<(), String> {
    let out = Command::new(sudo)
        .args(["-n", "systemctl", verb, unit])
        .output()
        .await
        .map_err(|e| format!("cannot run `{sudo} systemctl {verb} {unit}`: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    Err(format!(
        "systemctl {verb} {unit} failed ({}){}{stderr}",
        out.status,
        if stderr.is_empty() { "" } else { ": " }
    ))
}

/// [`run`], then tell the operator: `ok` as a log line on success, `Event::Error` otherwise.
pub async fn run_and_report(
    sudo: &str,
    verb: &str,
    unit: &str,
    tx: &mpsc::Sender<Event>,
    ok: &str,
) {
    let event = match run(sudo, verb, unit).await {
        Ok(()) => Event::LogLine(ok.to_string()),
        Err(message) => Event::Error {
            source: "systemctl".into(),
            message,
        },
    };
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx.send(event).await;
}

/// Where a unit lives (REQ-SVC-003/AC1): the user's systemd manager or the system's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

/// The command for `verb` on `unit`: `systemctl --user …` for a user unit, and
/// `<sudo> -n systemctl …` only for a system unit.
pub fn argv(scope: Scope, sudo: &str, verb: &str, unit: &str) -> (String, Vec<String>) {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect();
    match scope {
        Scope::User => ("systemctl".into(), s(&["--user", verb, unit])),
        Scope::System => (sudo.into(), s(&["-n", "systemctl", verb, unit])),
    }
}

/// The `journalctl` arguments that follow `unit` in its scope.
pub fn journal_args(scope: Scope, unit: &str) -> Vec<String> {
    let sel = match scope {
        Scope::User => "--user-unit",
        Scope::System => "-u",
    };
    [sel, unit, "-f", "-n", "30"]
        .iter()
        .map(|x| x.to_string())
        .collect()
}

/// A unit the user's manager knows is a user unit; anything else is treated as a system unit.
pub async fn detect_scope(unit: &str) -> Scope {
    let out = Command::new("systemctl")
        .args(["--user", "show", "-p", "LoadState", "--value", unit])
        .output()
        .await;
    match out {
        Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "loaded" => Scope::User,
        _ => Scope::System,
    }
}

/// `run` in the unit's own scope.
pub async fn run_scoped(scope: Scope, sudo: &str, verb: &str, unit: &str) -> Result<(), String> {
    let (program, args) = argv(scope, sudo, verb, unit);
    let out = Command::new(&program)
        .args(&args)
        .output()
        .await
        .map_err(|e| format!("cannot run `{program} {}`: {e}", args.join(" ")))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "systemctl {verb} {unit} failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    /// Verifies: REQ-SVC-003/AC1
    #[test]
    fn sudo_only_for_system_units() {
        assert_eq!(
            argv(Scope::User, "sudo", "restart", "lazyllama"),
            (
                "systemctl".to_string(),
                vec!["--user".into(), "restart".into(), "lazyllama".into()]
            )
        );
        assert_eq!(
            argv(Scope::System, "sudo", "stop", "llama-router"),
            (
                "sudo".to_string(),
                vec![
                    "-n".into(),
                    "systemctl".into(),
                    "stop".into(),
                    "llama-router".into()
                ]
            )
        );
    }

    /// Verifies: REQ-SVC-003/AC1, REQ-DMN-011/AC2
    #[test]
    fn journal_follows_the_unit_in_its_scope() {
        assert_eq!(
            journal_args(Scope::User, "u")[..2],
            ["--user-unit".to_string(), "u".into()]
        );
        assert_eq!(
            journal_args(Scope::System, "u")[..2],
            ["-u".to_string(), "u".into()]
        );
    }
}
