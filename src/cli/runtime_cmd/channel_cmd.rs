//! `lazyllama runtime validate|promote` (REQ-CLI-001, REQ-RT-012, REQ-RT-013).
use super::super::output::Exit;
use super::super::session;
use super::announce;
use serde_json::{Value, json};
use std::path::Path;

/// Exit 0 only for a build that passed and a main runtime that is back as it was: a failed
/// restore is 1, else a failed check 6 (verification failed, REQ-CLI-003/AC1).
pub(super) async fn validate(config: Option<&Path>, json: bool, id: &str, force: bool) -> Exit {
    let c = match session::connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let path = "/admin/runtime/validate";
    let body = json!({ "runtime": id, "force": force });
    let body = match announce(&c, path, &body, json).await {
        Ok(b) => b,
        Err(code) => return code,
    };
    // No time limit: the daemon waits for the streams and for the model to load.
    let v = match c.post_unbounded(path, &body).await {
        Ok(v) => v,
        Err(e) => return session::fail(&e, json),
    };
    let printed = session::emit(&v, json, validation_text);
    // a failed restore wins: the runtime is down
    if !v["restore_error"].is_null() {
        Exit::Error
    } else if v["pass"] != true {
        Exit::VerifyFailed
    } else {
        printed
    }
}

fn validation_text(v: &Value) -> String {
    let text = |k: &str| v[k].as_str().unwrap_or("?");
    let verdict = if v["pass"] == true {
        "passed"
    } else {
        "FAILED"
    };
    let mut s = format!(
        "runtime {}: validation {verdict} with profile {}\n",
        text("runtime"),
        text("profile")
    );
    for c in v["checks"].as_array().into_iter().flatten() {
        let mark = if c["ok"] == true { "ok " } else { "no " };
        let id = c["id"].as_str().unwrap_or("?");
        let detail = c["detail"].as_str().unwrap_or("");
        s.push_str(&format!("  {mark} {id}: {detail}\n"));
    }
    s.push_str(&format!("record: {}\n", text("record")));
    s.push_str(&format!(
        "main runtime: {}\n",
        text("restored").replace('_', " ")
    ));
    if let Some(w) = v["restore_warning"].as_str() {
        s.push_str(&format!("WARNING: {w}\n"));
    }
    if let Some(e) = v["restore_error"].as_str() {
        s.push_str(&format!("RESTORE FAILED: {e}\n"));
    }
    s.push_str(&format!("note: {}\n", text("note")));
    s
}

pub(super) async fn promote(config: Option<&Path>, json: bool, from: &str, to: &str) -> Exit {
    let body = json!({ "candidate": from, "target": to });
    session::act(
        config,
        json,
        "/admin/runtime/promote",
        &body,
        promotion_text,
    )
    .await
}

fn promotion_text(v: &Value) -> String {
    let text = |k: &str| v[k].as_str().unwrap_or("n/a");
    let mut s = format!(
        "promoted {} into {} (sha256 {})\n",
        text("candidate"),
        text("target"),
        text("binary_sha256")
    );
    if v["changed"] == true {
        s.push_str(&format!("backup: {}\n", text("backup")));
        s.push_str(&format!(
            "rollback: [runtimes.{}.previous] holds the replaced build\n",
            text("target")
        ));
    }
    for d in v["damaged_records"].as_array().into_iter().flatten() {
        s.push_str(&format!("damaged record: {}\n", d.as_str().unwrap_or("?")));
    }
    for k in ["env_note", "shared_note", "previous_note", "next"] {
        if let Some(line) = v[k].as_str() {
            s.push_str(&format!("{line}\n"));
        }
    }
    if let Some(e) = v["reload_error"].as_str() {
        s.push_str(&format!("the daemon did not reload the config: {e}\n"));
    }
    s
}
