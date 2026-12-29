//! `lazyllama profile show|apply|derive-baseline` (REQ-CLI-001, REQ-PROF-003, REQ-PROF-006).
use super::output::Exit;
use super::{runtime_cmd, session};
use serde_json::{Value, json};
use std::path::Path;

/// One path segment: a profile ID holds only these characters (REQ-CFG ID rule), so anything
/// else is refused here and never reaches the URL.
fn segment(id: &str) -> Option<&str> {
    crate::config::id_ok(id).then_some(id)
}

pub async fn show(id: &str, config: Option<&Path>, json: bool) -> Exit {
    let Some(id) = segment(id) else {
        super::output::report(json, "USAGE", &format!("{id:?} is not a profile ID"));
        return Exit::Usage;
    };
    session::show(config, json, &format!("/admin/profile/{id}"), describe).await
}

fn describe(v: &Value) -> String {
    let text = |k: &str| v[k].as_str().unwrap_or("n/a").to_string();
    let mut s = format!(
        "profile {}\nruntime {}\nmodel   {}\n",
        text("id"),
        text("runtime"),
        text("model")
    );
    for (title, key) in [("params", "params"), ("env", "process_env")] {
        for (k, val) in v[key].as_object().into_iter().flatten() {
            s.push_str(&format!("{title}.{k} = {val}\n"));
        }
    }
    match v["resolved"]["args"].as_array() {
        Some(a) => {
            let args: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            s.push_str(&format!("args    {}\n", args.join(" ")));
        }
        None => s.push_str(&format!("args    n/a ({})\n", text("resolved_note"))),
    }
    s
}

pub async fn apply(id: &str, force: bool, config: Option<&Path>, json: bool) -> Exit {
    let body = json!({ "profile": id, "force": force });
    runtime_cmd::change(config, json, "/admin/profile/apply", body).await
}

pub async fn derive_baseline(id: &str, new_id: &str, config: Option<&Path>, json: bool) -> Exit {
    let body = json!({ "profile": id, "as": new_id });
    session::act(config, json, "/admin/profile/derive-baseline", &body, |v| {
        let text = |k: &str| v[k].as_str().unwrap_or("n/a").to_string();
        let mut s = format!(
            "baseline {} derived from {} into {}\nbackup: {}\n",
            text("derived"),
            text("profile"),
            text("file"),
            text("backup")
        );
        if !v["reload_error"].is_null() {
            s.push_str(&format!(
                "the config reload failed: {}\n",
                v["reload_error"]
            ));
        }
        s
    })
    .await
}
