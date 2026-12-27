//! `lazyllama status` (REQ-CLI-001): `/v1/status`, as text or JSON.
use super::output::Exit;
use super::runtime_cmd::unavailable_features;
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

/// A measured number with `decimals` places; an unmeasured one stays `n/a` (INV-18).
fn num(v: &Value, decimals: usize) -> String {
    match v.as_f64() {
        Some(x) => format!("{x:.decimals$}"),
        None => text(v),
    }
}

fn human(v: &Value) -> String {
    let rt = &v["runtime"];
    let res = &v["resident"];
    let t = &v["telemetry"];
    let mut out = format!(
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
        num(&t["vram_used_mb"], 0),
        num(&t["vram_total_mb"], 0),
        num(&t["ram_used_gb"], 1),
        num(&t["ram_total_gb"], 1),
    );
    for (id, h) in v["helpers"].as_object().into_iter().flatten() {
        let why = h["reason"]
            .as_str()
            .map_or(String::new(), |r| format!(" ({r})"));
        out.push_str(&format!("helper:    {id} {}{why}\n", text(&h["state"])));
    }
    out.push_str(&unavailable_features(v));
    let fallback = &v["fallback_warning"];
    if let Some(id) = fallback["profile"].as_str() {
        out.push_str(&format!(
            "warning:   fallback profile {id} is not marked stable ({})\n",
            text(&fallback["reason"])
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Verifies: REQ-CLI-001/AC1
    #[test]
    fn telemetry_prints_rounded_and_unmeasured_as_na() {
        let v = serde_json::json!({
            "telemetry": {"vram_used_mb": 8505.0, "vram_total_mb": 12288.0,
                          "ram_used_gb": 11.215328216552734, "ram_total_gb": 30.945690155029297},
        });
        let out = human(&v);
        assert!(out.contains("vram:      8505 / 12288 MiB\n"), "{out}");
        assert!(out.contains("ram:       11.2 / 30.9 GB\n"), "{out}");
        let none = human(&serde_json::json!({"telemetry": {"ram_used_gb": null}}));
        assert!(none.contains("ram:       n/a / n/a GB\n"), "{none}");
    }
}
