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
        ProfileCmd::List => {
            session::show(config, json, "/admin/profiles", |v| {
                lines(v.as_array(), |p| {
                    format!(
                        "{:<16} {:<40} vram {} GB  ram {} GB\n",
                        p["id"].as_str().unwrap_or("?"),
                        p["model"].as_str().unwrap_or("?"),
                        p["est_vram_gb"]
                            .as_f64()
                            .map_or("n/a".into(), |x| x.to_string()),
                        p["est_ram_gb"]
                            .as_f64()
                            .map_or("n/a".into(), |x| x.to_string()),
                    )
                })
            })
            .await
        }
        ProfileCmd::Show { id } => profile_cmd::show(&id, config, json).await,
        ProfileCmd::Apply { id, force } => profile_cmd::apply(&id, force, config, json).await,
        ProfileCmd::DeriveBaseline { id, new_id } => {
            profile_cmd::derive_baseline(&id, &new_id, config, json).await
        }
    }
}

pub(super) fn lines(rows: Option<&Vec<Value>>, row: impl Fn(&Value) -> String) -> String {
    rows.map(|r| r.iter().map(row).collect())
        .unwrap_or_default()
}
