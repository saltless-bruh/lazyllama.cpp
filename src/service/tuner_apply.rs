//! Apply tuner settings to the router preset INI and restart the unit (moved from `main.rs`).
use crate::events::Event;
use crate::service::systemd;
use crate::storage::router_ini::{self, Upsert};
use std::path::PathBuf;
use tokio::sync::mpsc;

/// Write `kv` into `[section]` of `router_ini`, then restart `service`; every outcome is logged.
pub async fn apply(
    router_ini: PathBuf,
    section: String,
    kv: Vec<(String, String)>,
    service: String,
    tx: mpsc::Sender<Event>,
) {
    let router_ini = router_ini.to_string_lossy().into_owned();
    let svc_name = service;
    let tx_t = tx;
    let router_ini_path = router_ini.as_str();
    match router_ini::upsert_file(router_ini_path, &section, &kv).await {
        Upsert::Written => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_t
                .send(Event::LogLine(format!(
                    ">>> TUNER: [{}] updated. Restarting router...",
                    section
                )))
                .await;
            systemd::run_and_report("sudo", "restart", &svc_name, &tx_t, &format!(">>> TUNER: router restarted. If it does not come back, a key may be unsupported - check: journalctl -u {svc_name}")).await;
        }
        Upsert::WriteFailed => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_t
                .send(Event::LogLine(format!(
                    ">>> TUNER ERROR: cannot write {}",
                    router_ini_path
                )))
                .await;
        }
        Upsert::SectionMissing => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_t
                .send(Event::LogLine(format!(
                    ">>> TUNER ERROR: section [{}] not found in router.ini",
                    section
                )))
                .await;
        }
        Upsert::ReadFailed => {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx_t
                .send(Event::LogLine(format!(
                    ">>> TUNER ERROR: cannot read {}",
                    router_ini_path
                )))
                .await;
        }
    }
}
