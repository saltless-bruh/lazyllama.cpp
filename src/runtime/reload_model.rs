//! Making a model resident through the router, as the real router behaves (REQ-RT-010,
//! REQ-PROF-003): it reads its preset again only on `GET /models?reload=1`, `unload` only
//! signals, and a load while the old instance still runs is refused. `?reload=1` is not in
//! `--help`, so its effect is checked in the listing and never assumed (INV-02).
use super::instances::{Instances, LoadPath, ResidentUnit};
use super::preset;
use super::router::{UnitState, load_via_router, parse_models};
use super::switch::{SwitchError, Target, failed};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const UNLOAD_POLL: Duration = Duration::from_millis(100);

fn budget() -> Duration {
    Duration::from_millis(crate::config::MODEL_LOAD_MS)
}

/// Keys and values of one model: the `[*]` defaults and then its own section.
fn section_of(ini: &str, id: &str) -> BTreeMap<String, String> {
    let (mut globals, mut own) = (BTreeMap::new(), BTreeMap::new());
    let mut current = "";
    for line in ini.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name;
        } else if let Some((k, v)) = line.split_once('=') {
            let (k, v) = normal(k.trim(), v.trim());
            if current == "*" {
                globals.insert(k, v);
            } else if current == id {
                own.insert(k, v);
            }
        }
    }
    globals.extend(own);
    globals
}

/// The router lists a switch as `true`/`false`, and `no-x` as `x` inverted.
fn normal(key: &str, value: &str) -> (String, String) {
    let truth = match value {
        "true" | "1" | "on" | "enabled" => Some(true),
        "false" | "0" | "off" | "disabled" => Some(false),
        _ => None,
    };
    let (key, truth) = match key.strip_prefix("no-") {
        Some(positive) if truth.is_some() => (positive, truth.map(|t| !t)),
        _ => (key, truth),
    };
    let value = truth.map_or_else(|| value.to_string(), |t| t.to_string());
    (key.to_string(), value)
}

impl Instances {
    async fn listing(&self, query: &str, timeout: Duration) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/models{query}", self.main_cfg.port);
        let answer = self
            .http
            .get(&url)
            .bearer_auth(&self.main_cfg.api_key)
            .timeout(timeout)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| format!("GET /models{query}: {e}"))?;
        answer
            .json()
            .await
            .map_err(|e| format!("GET /models{query}: {e}"))
    }

    /// Whether the router lists `id` as READY now. A listing that cannot be read is no.
    pub(super) async fn model_ready(&self, id: &str) -> bool {
        self.listing("", Duration::from_millis(1500))
            .await
            .is_ok_and(|l| super::router::ready_ids(&l).iter().any(|m| m == id))
    }

    /// Unload every resident model and wait until the router says each is gone.
    async fn unload_all(self: &Arc<Self>) -> Result<(), SwitchError> {
        let deadline = Instant::now() + budget();
        let mut asked = false;
        loop {
            let listing = self
                .listing("", Duration::from_millis(1500))
                .await
                .map_err(|e| failed("cannot list the models", e))?;
            let resident: Vec<String> = parse_models(&listing)
                .into_iter()
                .filter(|m| !matches!(m.state, Ok(UnitState::Unloaded | UnitState::Failed)))
                .map(|m| m.id)
                .collect();
            if resident.is_empty() {
                self.loaded_by_us.clear();
                return Ok(());
            }
            if !asked {
                for id in &resident {
                    // a refusal here is settled by the poll: gone is gone, resident is an error
                    if let Err(e) = self.unload_model(id, LoadPath::NativeApi).await {
                        self.shared.log(format!("runtime: unload {id}: {e}"));
                    }
                }
                asked = true;
            }
            if Instant::now() >= deadline {
                return Err(failed(
                    "models were not unloaded in time",
                    resident.join(", "),
                ));
            }
            tokio::time::sleep(UNLOAD_POLL).await;
        }
    }

    /// Unload what is resident, load the target, wait until READY, then record it as applied.
    pub(super) async fn load_target(self: &Arc<Self>, target: &Target) -> Result<(), SwitchError> {
        let Some((id, hash)) = &target.load else {
            return Ok(());
        };
        self.unload_all().await?;
        let base = format!("http://127.0.0.1:{}", self.main_cfg.port);
        let was_ours = self.loaded_by_us.begin(id);
        let key = Some(self.main_cfg.api_key.as_str());
        if let Err(e) = load_via_router(&self.http, &base, key, id, budget()).await {
            self.loaded_by_us.failed(id, was_ours);
            return Err(failed("the model was not loaded", e));
        }
        self.loaded_by_us.only(id);
        self.mark_applied(id, hash.clone()).await;
        Ok(())
    }

    /// Write the preset again, have the router read it and check that its listing shows it.
    /// A router that does not is an error: restarting it would contradict what was announced.
    pub(super) async fn reread_preset(
        &self,
        unit: &ResidentUnit,
        id: &str,
    ) -> Result<(), SwitchError> {
        let facts = self
            .runtime_facts(&unit.runtime)
            .await
            .map_err(SwitchError::Refused)?;
        let hex = super::env::hex(&unit.env_hash);
        let file = preset::preset_path(&self.main_cfg.state_dir, &unit.runtime, &hex)
            .map_err(|e| failed("cannot name the preset", e))?;
        let before = std::fs::read_to_string(&file).ok();
        self.rewrite_preset(unit, &facts.caps)
            .map_err(|e| failed("cannot write the preset", e))?;
        let written =
            std::fs::read_to_string(&file).map_err(|e| failed("cannot read the preset back", e))?;
        let checked = match self.listing("?reload=1", budget()).await {
            Ok(l) => confirm(&l, id, before.as_deref().unwrap_or_default(), &written),
            Err(e) => Err(e),
        };
        checked.map_err(|why| {
            // the file says again what the router holds, so the next try checks the same
            if let Some(old) = &before
                && let Err(e) = preset::write(&self.main_cfg.state_dir, &unit.runtime, &hex, old)
            {
                self.shared
                    .log(format!("runtime: preset not restored: {e}"));
            }
            failed(
                "the router did not take the new preset; run `lazyllama service restart`",
                why,
            )
        })
    }
}

/// Does the listing show the preset of `id` as `written`, without the keys that were removed?
fn confirm(listing: &Value, id: &str, before: &str, written: &str) -> Result<(), String> {
    let entry = listing["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["id"] == id)
        .ok_or_else(|| format!("its listing has no model {id:?}"))?;
    let shown = entry["status"]["preset"]
        .as_str()
        .ok_or("its listing shows no preset, so the change cannot be confirmed")?;
    let shown = section_of(shown, id);
    let new = section_of(written, id);
    for (k, v) in &new {
        if shown.get(k) != Some(v) {
            let got = shown.get(k).map_or("nothing", String::as_str);
            return Err(format!("its preset has {k} = {got}, not {v}"));
        }
    }
    match section_of(before, id)
        .keys()
        .find(|k| !new.contains_key(*k) && shown.contains_key(*k))
    {
        Some(k) => Err(format!("its preset still has {k}")),
        None => Ok(()),
    }
}
