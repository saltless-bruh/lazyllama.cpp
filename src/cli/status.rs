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

/// The commit of the runtime, or why `/v1/status` has none (INV-18).
fn commit(rt: &Value) -> String {
    match rt["commit"].as_str() {
        Some(c) => c.to_string(),
        None => {
            let why = rt["unknown_reason"].as_str().unwrap_or("no reason given");
            format!("n/a ({why})")
        }
    }
}

/// One line per profile that cannot be used (REQ-CFG-006/AC2), or why that is not known.
/// Nothing when every profile is usable.
fn unavailable_profiles(v: &Value) -> String {
    if let Some(why) = v["unavailable_error"].as_str() {
        return format!("unavailable: n/a ({why})\n");
    }
    let rows = v["unavailable"].as_array().into_iter().flatten();
    rows.map(|u| {
        format!(
            "unavailable: {} {}: {}\n",
            text(&u["id"]),
            text(&u["code"]),
            text(&u["reason"])
        )
    })
    .collect()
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
        "daemon:    {}\nversion:   {}\nruntime:   {} ({}) health {} commit {}\nresident:  {} since {}\n\
         residency: {}\nvram:      {} / {} MiB\nram:       {} / {} GB\n",
        text(&v["daemon_state"]),
        text(&v["version"]),
        text(&rt["id"]),
        text(&rt["mode"]),
        text(&rt["health"]),
        commit(rt),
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
    out.push_str(&unavailable_profiles(v));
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

    /// Verifies: REQ-CFG-006/AC2
    #[test]
    fn each_unavailable_profile_is_printed_with_code_and_reason() {
        let out = human(&serde_json::json!({"unavailable": [
            {"id": "A", "code": "MODEL_NOT_FOUND", "reason": "no file"},
            {"id": "B", "code": "RUNTIME_NOT_FOUND", "reason": "no binary"},
        ]}));
        assert!(
            out.contains("unavailable: A MODEL_NOT_FOUND: no file\n"),
            "{out}"
        );
        assert!(
            out.contains("unavailable: B RUNTIME_NOT_FOUND: no binary\n"),
            "{out}"
        );
        let none = human(&serde_json::json!({"unavailable": []}));
        assert!(!none.contains("unavailable"), "{none}");
        let lost = human(&serde_json::json!({"unavailable_error": "the check ended"}));
        assert!(
            lost.contains("unavailable: n/a (the check ended)\n"),
            "{lost}"
        );
    }

    /// Verifies: REQ-PRX-015/AC1
    #[test]
    fn the_runtime_line_shows_the_commit_or_why_there_is_none() {
        let line = |rt: serde_json::Value| {
            let out = human(&serde_json::json!({ "runtime": rt }));
            let found = out.lines().find(|l| l.starts_with("runtime:"));
            found.unwrap().to_string()
        };
        let known = line(serde_json::json!({
            "id": "up", "mode": "managed", "health": "healthy", "commit": "8cef8201a",
        }));
        assert_eq!(
            known,
            "runtime:   up (managed) health healthy commit 8cef8201a"
        );
        let unknown = line(serde_json::json!({
            "id": "up", "mode": "managed", "health": "healthy", "commit": null,
            "unknown_reason": "commit: not read",
        }));
        assert_eq!(
            unknown,
            "runtime:   up (managed) health healthy commit n/a (commit: not read)"
        );
    }
}
