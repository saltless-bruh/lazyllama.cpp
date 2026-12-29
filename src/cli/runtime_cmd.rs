//! `lazyllama runtime list|use` (REQ-CLI-001, REQ-RT-006, REQ-RT-010), and the two-step
//! "say first, then change" flow that `profile apply` shares.
mod channel_cmd;

use super::args::RuntimeCmd;
use super::catalog::lines;
use super::output::{Exit, outln, report};
use super::session;
use crate::client::Client;
use serde_json::{Value, json};
use std::path::Path;

/// Characters of a commit or hash shown in text output.
const SHORT: usize = 12;

pub async fn run(cmd: RuntimeCmd, config: Option<&Path>, json: bool) -> Exit {
    match cmd {
        RuntimeCmd::List => session::show(config, json, "/admin/runtimes", list_text).await,
        RuntimeCmd::Use { id, force } => {
            let body = json!({ "runtime": id, "force": force });
            change(config, json, "/admin/runtime/use", body).await
        }
        RuntimeCmd::Validate { id, force } => channel_cmd::validate(config, json, &id, force).await,
        RuntimeCmd::Promote { candidate, target } => {
            channel_cmd::promote(config, json, &candidate, &target).await
        }
    }
}

/// The runtimes, then what external mode adds: why there is none, the features it lacks and
/// whose fingerprint it shows.
fn list_text(v: &Value) -> String {
    let mut out = lines(v["runtimes"].as_array(), |r| row(r) + &running_note(r));
    if let Some(why) = v["reason"].as_str() {
        out.push_str(&format!("{why}\n"));
    }
    out.push_str(&unavailable_features(v));
    if let Some(note) = v["note"].as_str() {
        out.push_str(&format!("note: {note}\n"));
    }
    out
}

/// One line per feature the daemon reports as unavailable (REQ-RT-019/AC2).
pub(super) fn unavailable_features(v: &Value) -> String {
    let rows = v["unavailable_features"].as_array();
    rows.into_iter()
        .flatten()
        .map(|f| {
            let name = f["feature"].as_str().unwrap_or("?");
            let why = f["reason"].as_str().unwrap_or("no reason given");
            format!("{name}: {why}\n")
        })
        .collect()
}

/// The first characters of a measured value, or `n/a` with the reason (INV-18).
fn short(fingerprint: &Value, key: &str) -> String {
    match fingerprint[key].as_str() {
        Some(v) => v.chars().take(SHORT).collect(),
        None => {
            let why = fingerprint[format!("{key}_source")].as_str();
            format!("n/a ({})", why.unwrap_or("not probed"))
        }
    }
}

/// Said under a row whose process is another build than the configured file.
fn running_note(r: &Value) -> String {
    let b = &r["running_build"];
    if b["differs_from_configured"] != true {
        return String::new();
    }
    let sha: String = b["binary_sha256"]
        .as_str()
        .unwrap_or("n/a")
        .chars()
        .take(SHORT)
        .collect();
    format!(
        "    RUNNING another build: sha256 {sha} of {}; the row above is the configured file \
         (`lazyllama service restart` starts it)\n",
        b["server"].as_str().unwrap_or("?")
    )
}

fn row(r: &Value) -> String {
    let mark = if r["active"] == true { "*" } else { " " };
    let id = r["id"].as_str().unwrap_or("?");
    if r["available"] != true {
        let why = r["reason"].as_str().unwrap_or("no reason given");
        return format!("{mark} {id:<12} unavailable: {why}\n");
    }
    let present: Vec<&str> = r["capabilities"]
        .as_object()
        .map(|c| {
            c.iter()
                .filter(|(_, v)| v["present"] == true)
                .map(|(k, _)| k.as_str())
                .collect()
        })
        .unwrap_or_default();
    format!(
        "{mark} {id:<12} commit {}  sha256 {}\n    capabilities: {}\n",
        short(&r["fingerprint"], "commit"),
        short(&r["fingerprint"], "binary_sha256"),
        present.join(", ")
    )
}

const STOPPED_MEANWHILE: &str = "the runtime was stopped in the meantime; nothing was changed";

/// POST `path` as a change of the resident unit: first ask what the change is (`dry_run`), say
/// it and the request counts, and only then make it (REQ-PROF-003/AC2). With `--json` the
/// statement goes to stderr, so stdout stays one JSON value.
pub(super) async fn change(config: Option<&Path>, json: bool, path: &str, body: Value) -> Exit {
    let c = match session::connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    if let Err(code) = announce(&c, path, &body, json).await {
        return code;
    }
    // No time limit: the daemon waits for the active streams to end (REQ-RT-010/AC1).
    match c.post_unbounded(path, &body).await {
        Ok(v) => session::emit(&v, json, result_line),
        Err(e) => session::fail(&e, json),
    }
}

pub(super) async fn announce(c: &Client, path: &str, body: &Value, json: bool) -> Result<(), Exit> {
    let say = |line: String| {
        if json {
            eprintln!("{line}");
        } else {
            outln(line);
        }
    };
    let stopped = async || {
        c.runtime_stopped()
            .await
            .map_err(|e| session::fail(&e, json))
    };
    let ran = !stopped().await?;
    let mut ask = body.clone();
    ask["dry_run"] = json!(true);
    let plan = c
        .post(path, &ask)
        .await
        .map_err(|e| session::fail(&e, json))?;
    let counts = c
        .get("/admin/requests")
        .await
        .map_err(|e| session::fail(&e, json))?;
    let (active, queued) = (&counts["active"], &counts["queued"]);
    say(plan["statement"].as_str().unwrap_or("?").to_string());
    say(format!("requests: {active} active, {queued} queued"));
    if plan["change"] != "none" && active.as_u64().unwrap_or(0) > 0 {
        say(if body["force"] == true {
            "cancelling the active streams (--force)".to_string()
        } else {
            "waiting for the active streams to end (Ctrl-C gives up; --force cancels them)".into()
        });
    }
    // the change is a request of its own: the daemon cannot know of a stop that came between
    if ran && stopped().await? {
        report(json, "REJECTED", STOPPED_MEANWHILE);
        return Err(Exit::Rejected);
    }
    Ok(())
}

fn result_line(v: &Value) -> String {
    let pid = |k: &str| v[k].as_u64().map_or("n/a".into(), |p| p.to_string());
    let what = match v["profile"].as_str() {
        Some(p) => format!("profile {p}"),
        None => format!("runtime {}", v["runtime"].as_str().unwrap_or("?")),
    };
    if v["change"] == "none" {
        return format!("{what}: already applied (pid {})\n", pid("pid_after"));
    }
    format!(
        "{what}: applied (pid {} -> {}, {} stream(s) cancelled)\n",
        pid("pid_before"),
        pid("pid_after"),
        v["cancelled"]
    )
}
