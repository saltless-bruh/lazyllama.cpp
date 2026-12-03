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
    let path = router_ini.to_string_lossy();
    match router_ini::upsert_file(&path, &section, &kv).await {
        Upsert::Written => {
            log(
                &tx,
                format!(">>> TUNER: [{section}] updated. Restarting router..."),
            )
            .await;
            let ok = format!(
                ">>> TUNER: router restarted. If it does not come back, a key may be unsupported - check: journalctl -u {service}"
            );
            systemd::run_and_report("sudo", "restart", &service, &tx, &ok).await;
        }
        Upsert::WriteFailed => log(&tx, format!(">>> TUNER ERROR: cannot write {path}")).await,
        Upsert::SectionMissing => {
            log(
                &tx,
                format!(">>> TUNER ERROR: section [{section}] not found in router.ini"),
            )
            .await;
        }
        Upsert::ReadFailed => log(&tx, format!(">>> TUNER ERROR: cannot read {path}")).await,
    }
}

async fn log(tx: &mpsc::Sender<Event>, line: String) {
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx.send(Event::LogLine(line)).await;
}
