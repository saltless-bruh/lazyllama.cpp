//! `saltnitor status` (REQ-CLI-001): `/v1/status`, as text or JSON.
use super::output::Exit;
use super::session;
use serde_json::Value;
use std::path::Path;

pub async fn run(config: Option<&Path>, json: bool) -> Exit {
    session::show(config, json, "/v1/status", human).await
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "n/a".into(),
        other => other.to_string(),
    }
}

fn human(v: &Value) -> String {
    let rt = &v["runtime"];
    let res = &v["resident"];
    let t = &v["telemetry"];
    format!(
        "daemon:    {}\nversion:   {}\nruntime:   {} ({}) health {}\nresident:  {} since {}\n\
         residency: {}\nvram:      {} / {} MiB\nram:       {} / {} GB\n",
        text(&v["daemon_state"]),
        text(&v["version"]),
        text(&rt["id"]),
        text(&rt["mode"]),
        text(&rt["health"]),
        text(&res["profile"]),
        text(&res["since"]),
        text(&v["startup_residency"]),
        text(&t["vram_used_mb"]),
        text(&t["vram_total_mb"]),
        text(&t["ram_used_gb"]),
        text(&t["ram_total_gb"]),
    )
}
