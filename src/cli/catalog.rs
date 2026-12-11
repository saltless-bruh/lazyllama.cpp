//! `saltnitor model list` and `saltnitor profile list` (REQ-CLI-001).
use super::args::{ModelCmd, ProfileCmd};
use super::output::{Exit, not_available};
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
        ProfileCmd::Show(_) => not_available("profile show", json),
        ProfileCmd::Apply(_) => not_available("profile apply", json),
        ProfileCmd::DeriveBaseline(_) => not_available("profile derive-baseline", json),
    }
}

pub(super) fn lines(rows: Option<&Vec<Value>>, row: impl Fn(&Value) -> String) -> String {
    rows.map(|r| r.iter().map(row).collect())
        .unwrap_or_default()
}
