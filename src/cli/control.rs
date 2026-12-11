//! `lazyllama service …` and `lazyllama process …` (REQ-CLI-001, REQ-SVC-005).
use super::args::{ProcessCmd, ServiceCmd};
use super::catalog::lines;
use super::output::Exit;
use super::session;
use serde_json::{Value, json};
use std::path::Path;

pub async fn service(cmd: ServiceCmd, config: Option<&Path>, json: bool) -> Exit {
    let verb = match cmd {
        ServiceCmd::Start => "start",
        ServiceCmd::Stop { yes: false } => return session::needs_yes("service stop", json),
        ServiceCmd::Stop { yes: true } => "stop",
        ServiceCmd::Restart => "restart",
    };
    let path = format!("/admin/runtime/{verb}");
    session::act(config, json, &path, &Value::Null, |v| {
        format!(
            "runtime: {verb} ok ({})\n",
            v["mode"].as_str().unwrap_or("?")
        )
    })
    .await
}

pub async fn process(cmd: ProcessCmd, config: Option<&Path>, json: bool) -> Exit {
    let (pid, verb) = match cmd {
        ProcessCmd::List => {
            return session::show(config, json, "/admin/processes", |v| {
                lines(v.as_array(), |p| {
                    format!(
                        "{:>8} {:<24} {:>8.1} MB  gpu {}\n",
                        p["pid"],
                        p["name"].as_str().unwrap_or("?"),
                        p["memory_bytes"].as_f64().unwrap_or(0.0) / 1e6,
                        p["gpu_memory_bytes"]
                            .as_f64()
                            .map_or("n/a".into(), |b| format!("{:.1} MB", b / 1e6)),
                    )
                })
            })
            .await;
        }
        ProcessCmd::Term { pid } => (pid, "term"),
        ProcessCmd::Kill { yes: false, .. } => return session::needs_yes("process kill", json),
        ProcessCmd::Kill { pid, yes: true } => (pid, "kill"),
    };
    let c = match session::connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    // The daemon re-checks identity against what was listed (start time, uid) before signalling.
    let table = match c.get("/admin/processes").await {
        Ok(t) => t,
        Err(e) => return session::fail(&e, json),
    };
    let Some(row) = table
        .as_array()
        .and_then(|r| r.iter().find(|p| p["pid"].as_u64() == Some(u64::from(pid))))
    else {
        let msg = format!("pid {pid} is not in the daemon's process table");
        super::output::report(json, "ERROR", &msg);
        return Exit::Error;
    };
    let body = json!({
        "name": row["name"],
        "start_time_ticks": row["start_time_ticks"],
        "uid": row["uid"],
    });
    match c
        .post(&format!("/admin/processes/{pid}/{verb}"), &body)
        .await
    {
        Ok(v) => session::emit(&v, json, |v| {
            format!("{}\n", v["result"].as_str().unwrap_or("sent"))
        }),
        Err(e) => session::fail(&e, json),
    }
}
