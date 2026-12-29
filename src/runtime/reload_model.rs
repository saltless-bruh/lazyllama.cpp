//! Making a model resident through the router, as the real router behaves (REQ-RT-010,
//! REQ-PROF-003): it reads its preset again only on `GET /models?reload=1`, `unload` only
//! signals, and a load while the old instance still runs is refused. `?reload=1` is not in
//! `--help`, so its effect is checked in the listing and never assumed (INV-02).
use super::capability::CapabilitySet;
use super::instances::{Instances, LoadPath, ResidentUnit};
use super::preset;
use super::preset_listing::{confirm, globals_shown};
use super::router::{UnitState, load_via_router, parse_models};
use super::switch::{SwitchError, Target, failed};
use crate::config::ConfigV2;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

const UNLOAD_POLL: Duration = Duration::from_millis(100);

fn budget() -> Duration {
    Duration::from_millis(crate::config::MODEL_LOAD_MS)
}

impl Instances {
    pub(super) async fn listing(&self, query: &str, timeout: Duration) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/models{query}", self.keyed_port()?);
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
                self.shared.resident.clear();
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

    /// The model the router holds READY now; `None` when it holds none.
    pub(super) async fn loaded_model(&self) -> Result<Option<String>, String> {
        let listing = self.listing("", Duration::from_millis(1500)).await?;
        Ok(super::router::ready_ids(&listing).into_iter().next())
    }

    /// Load `id` into a router that holds nothing, and wait until it is READY.
    pub(super) async fn load_again(&self, id: &str) -> Result<(), String> {
        // the gate, not `keyed_port`, decides when the key is sent: the load is waited out
        let base = format!("http://127.0.0.1:{}", self.main_cfg.port);
        let gate = self.load_gate().await;
        let epoch = self.shared.resident.epoch();
        let was_ours = self.loaded_by_us.begin(id);
        let key = Some(self.main_cfg.api_key.as_str());
        let load = load_via_router(&self.http, &base, key, id, budget(), &gate);
        if let Err(e) = gate.while_alive(load).await {
            self.loaded_by_us.failed(id, was_ours);
            return Err(e);
        }
        self.loaded_by_us.only(id);
        self.shared.resident.loaded(epoch, id);
        Ok(())
    }

    /// Unload what is resident, load the target, wait until READY, then record it as applied.
    pub(super) async fn load_target(self: &Arc<Self>, target: &Target) -> Result<(), SwitchError> {
        let Some((id, hash)) = &target.load else {
            return Ok(());
        };
        self.unload_all().await?;
        let base = format!("http://127.0.0.1:{}", self.main_cfg.port);
        let gate = self.load_gate().await;
        let epoch = self.shared.resident.epoch();
        let was_ours = self.loaded_by_us.begin(id);
        let key = Some(self.main_cfg.api_key.as_str());
        let load = load_via_router(&self.http, &base, key, id, budget(), &gate);
        if let Err(e) = gate.while_alive(load).await {
            self.loaded_by_us.failed(id, was_ours);
            return Err(failed("the model was not loaded", e));
        }
        self.loaded_by_us.only(id);
        self.shared.resident.loaded(epoch, id);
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
        let caps = self
            .working_caps(&unit.runtime)
            .await
            .map_err(SwitchError::Refused)?;
        let hex = super::env::hex(&unit.env_hash);
        let file = preset::preset_path(&self.main_cfg.state_dir, &unit.runtime, &hex)
            .map_err(|e| failed("cannot name the preset", e))?;
        let before = std::fs::read_to_string(&file).ok();
        // one reading of the config: what is recorded below is what was written
        let cfg = self.config();
        self.rewrite_preset(&cfg, unit, &caps)
            .await
            .map_err(|e| failed("cannot write the preset", e))?;
        let written =
            std::fs::read_to_string(&file).map_err(|e| failed("cannot read the preset back", e))?;
        let checked = match self.listing("?reload=1", budget()).await {
            Ok(l) => confirm(
                &caps,
                &l,
                id,
                before.as_deref().unwrap_or_default(),
                &written,
            )
            .map(|()| l),
            Err(e) => Err(e),
        };
        if checked.is_err() {
            // the reread may have unloaded the model
            let ready = self.loaded_model().await.ok().flatten();
            self.shared.resident.keep_if_listed(ready.as_slice());
        }
        let why = match checked {
            Ok(listing) => {
                self.record_globals(&cfg, unit, &caps, &listing, &written);
                let old = before.as_deref().unwrap_or_default();
                self.record_profiles(&cfg, unit, &caps, &listing, old, &written);
                return Ok(());
            }
            Err(why) => why,
        };
        let back = match &before {
            Some(old) => self.put_back(&caps, unit, id, &written, old).await,
            None => false,
        };
        let router = if back {
            "the old preset is back in the router"
        } else {
            self.clear_applied().await;
            "the router may still hold the new preset"
        };
        Err(failed(
            "the router did not take the new preset; run `lazyllama service restart`",
            format!("{why}; {router}, and the model may have been unloaded"),
        ))
    }

    /// The router holds the new `[*]` keys now, without a new start (REQ-CFG-011/AC3). They
    /// are recorded only when its listing proves it: else they stay pending.
    fn record_globals(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
        listing: &Value,
        written: &str,
    ) {
        let identity = &self.shared.identity;
        let held = identity
            .last_start()
            .filter(|l| l.runtime == unit.runtime)
            .and_then(|l| l.def);
        let (Some(held), Some(now)) = (held, cfg.runtimes.get(&unit.runtime)) else {
            return;
        };
        let (held, now) = (&held.preset_globals, &now.preset_globals);
        if globals_shown(caps, listing, written, held, now) {
            identity.preset_reread(&unit.runtime, now);
        }
    }

    /// The router holds these profiles now (REQ-CFG-011/AC3): each only when its listing shows
    /// its section as written. A removed one is gone only when the listing has it no more.
    fn record_profiles(
        &self,
        cfg: &ConfigV2,
        unit: &ResidentUnit,
        caps: &CapabilitySet,
        listing: &Value,
        before: &str,
        written: &str,
    ) {
        let shown = self
            .group_members(cfg, unit)
            .filter(|(id, _)| confirm(caps, listing, id, before, written).is_ok())
            .map(|(id, p)| (id.clone(), p.clone()))
            .collect();
        let listed = |id: &str| {
            let models = listing["data"].as_array();
            models.is_some_and(|d| d.iter().any(|m| m["id"] == id))
        };
        self.shared
            .identity
            .profiles_reread(&unit.runtime, shown, |id| !listed(id));
    }

    /// Write `old` again and have the router read it. `true` when its listing shows it.
    async fn put_back(
        &self,
        caps: &CapabilitySet,
        unit: &ResidentUnit,
        id: &str,
        written: &str,
        old: &str,
    ) -> bool {
        let hex = super::env::hex(&unit.env_hash);
        let dir = &self.main_cfg.state_dir;
        if let Err(e) = preset::write_off_worker(dir, &unit.runtime, &hex, old).await {
            self.shared
                .log(format!("runtime: preset not restored: {e}"));
            return false;
        }
        match self.listing("?reload=1", budget()).await {
            Ok(l) => confirm(caps, &l, id, written, old).is_ok(),
            Err(e) => {
                self.shared.log(format!("runtime: preset not reread: {e}"));
                false
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::{Instances, ResidentUnit, Target};
    use crate::proxy::UpstreamState;
    use crate::runtime::monitor::tests::bare;
    use fake_llama_server::{Handle, ModelsShape, Scenario};
    use std::sync::Arc;
    use std::time::Duration;

    async fn until(what: &str, done: impl Fn() -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(tokio::time::Instant::now() < end, "never: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn requests(fake: &Handle) -> usize {
        fake.recorder.of_kind("request").len()
    }

    /// The load of `A` by `load_target` (`again`: by `load_again`), with the runtime not shown
    /// to be `Up` for a while in the middle of it.
    async fn a_load_with_a_gap(again: bool) {
        let dir = tempfile::tempdir().unwrap();
        let loads_end = dir.path().join("loads-end");
        let scenario = Scenario {
            models_shape: ModelsShape::Legacy,
            hold_loads_until: Some(loads_end.clone()),
            ..Scenario::default()
        }
        .with_model("A", false);
        let fake = fake_llama_server::spawn(scenario).await;
        let (inst, _shared) = bare(fake.addr.port());
        inst.ready.send_replace(UpstreamState::Up);
        let loader: Arc<Instances> = inst.clone();
        let load = tokio::spawn(async move {
            if again {
                return loader.load_again("A").await;
            }
            let target = Target {
                unit: ResidentUnit {
                    runtime: "r".into(),
                    profile: None,
                    env_hash: Default::default(),
                },
                load: Some(("A".into(), "hash".into())),
            };
            loader.load_target(&target).await.map_err(|e| e.to_string())
        });
        until("the load is polled", || requests(&fake) >= 4).await;
        inst.ready.send_replace(UpstreamState::Starting);
        // a poll that was on its way may still arrive
        tokio::time::sleep(Duration::from_millis(300)).await;
        let quiet = requests(&fake);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(requests(&fake), quiet, "a request was sent in the gap");
        assert!(!load.is_finished(), "the load was abandoned");
        std::fs::write(&loads_end, "").unwrap();
        inst.ready.send_replace(UpstreamState::Up);
        let done = tokio::time::timeout(Duration::from_secs(10), load).await;
        assert_eq!(done.expect("the load ends").unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn a_switch_load_waits_out_a_runtime_that_is_not_shown_to_be_up() {
        a_load_with_a_gap(false).await;
    }

    #[tokio::test]
    async fn a_restored_load_waits_out_a_runtime_that_is_not_shown_to_be_up() {
        a_load_with_a_gap(true).await;
    }
}
