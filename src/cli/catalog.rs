//! `lazyllama model list` and `lazyllama profile list` (REQ-CLI-001).
use super::args::{ModelCmd, ProfileCmd};
use super::output::Exit;
use super::profile_cmd;
use super::session;
use serde_json::Value;
use std::path::Path;

pub async fn model(cmd: ModelCmd, config: Option<&Path>, json: bool) -> Exit {
    match cmd {
        ModelCmd::List => {
            session::show(config, json, "/v1/models", |v| {
                lines(v["data"].as_array(), |m| {
                    format!("{}\n", m["id"].as_str().unwrap_or("?"))
                })
            })
            .await
        }
    }
}

pub async fn profile(cmd: ProfileCmd, config: Option<&Path>, json: bool) -> Exit {
    match cmd {
        ProfileCmd::List => list_profiles(config, json).await,
        ProfileCmd::Show { id } => profile_cmd::show(&id, config, json).await,
        ProfileCmd::Apply { id, force } => profile_cmd::apply(&id, force, config, json).await,
        ProfileCmd::DeriveBaseline { id, new_id } => {
            profile_cmd::derive_baseline(&id, &new_id, config, json).await
        }
    }
}

/// `/admin/profiles`, and for the text output the availability that `/v1/status` reports
/// (REQ-CFG-006/AC2). `--json` prints the profile rows as the daemon gives them.
async fn list_profiles(config: Option<&Path>, json: bool) -> Exit {
    let c = match session::connect(config, json).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let rows = match c.get("/admin/profiles").await {
        Ok(v) => v,
        Err(e) => return session::fail(&e, json),
    };
    if json {
        return session::emit(&rows, json, |_| String::new());
    }
    let status = match c.get("/v1/status").await {
        Ok(v) => v,
        Err(e) => serde_json::json!({ "unavailable_error": e.to_string() }),
    };
    session::emit(&rows, json, |v| profile_lines(v, &status))
}

/// One row per profile, with a line under each that cannot be used.
fn profile_lines(rows: &Value, status: &Value) -> String {
    let unavailable = status["unavailable"].as_array();
    let mut out = lines(rows.as_array(), |p| {
        let row = format!(
            "{:<16} {:<40} vram {} GB  ram {} GB\n",
            p["id"].as_str().unwrap_or("?"),
            p["model"].as_str().unwrap_or("?"),
            p["est_vram_gb"]
                .as_f64()
                .map_or("n/a".into(), |x| x.to_string()),
            p["est_ram_gb"]
                .as_f64()
                .map_or("n/a".into(), |x| x.to_string()),
        );
        let why: String = unavailable
            .into_iter()
            .flatten()
            .filter(|u| u["id"] == p["id"])
            .map(|u| {
                format!(
                    "    unavailable: {}: {}\n",
                    u["code"].as_str().unwrap_or("?"),
                    u["reason"].as_str().unwrap_or("no reason given")
                )
            })
            .collect();
        row + &why
    });
    if let Some(why) = status["unavailable_error"].as_str() {
        out.push_str(&format!("unavailable: n/a ({why})\n"));
    }
    out
}

pub(super) fn lines(rows: Option<&Vec<Value>>, row: impl Fn(&Value) -> String) -> String {
    rows.map(|r| r.iter().map(row).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Verifies: REQ-CFG-006/AC2
    #[test]
    fn an_unmeasured_availability_is_said_and_usable_profiles_get_no_line() {
        let rows = json!([{"id": "A", "model": "a.gguf"}]);
        let lost = profile_lines(&rows, &json!({"unavailable_error": "the check ended"}));
        assert!(
            lost.ends_with("unavailable: n/a (the check ended)\n"),
            "{lost}"
        );
        let fine = profile_lines(&rows, &json!({"unavailable": []}));
        assert!(!fine.contains("unavailable"), "{fine}");
    }
}
