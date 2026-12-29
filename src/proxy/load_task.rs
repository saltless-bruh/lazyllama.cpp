//! The load itself (DEC-03): the warm-up request and the bookkeeping around it, in a task that
//! holds the ensure lock. A client that goes away drops its handler, not this task, so the lock
//! is held for as long as the router loads.
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{OwnedMutexGuard, mpsc, watch};

use super::router_list::RouterList;
use super::{ControlApi, KeyGate};
use crate::daemon::residency::ResidentSlot;
use crate::events::{Event, LoadOutcome};

/// What a load needs of the `ControlApi`, owned by the task.
struct Loader {
    http: reqwest::Client,
    router_base: String,
    bearer: Option<String>,
    load_budget: Duration,
    tx: mpsc::Sender<Event>,
    loaded: Option<crate::runtime::router::LoadedModels>,
    gate: KeyGate,
    /// Managed mode: asked for the runtime's recorded PID.
    instances: Option<Arc<crate::runtime::instances::Instances>>,
    stops: Option<watch::Receiver<u64>>,
    resident: Option<Arc<ResidentSlot>>,
    /// Asked after a failed load: what the router lists as READY.
    router: RouterList,
}

impl ControlApi {
    /// Load `profile` under `lock` and return the time it took, in ms. The caller may drop this
    /// future: the load goes on, and the lock is released when it has ended.
    pub(super) async fn load(
        &self,
        profile: &str,
        lock: OwnedMutexGuard<()>,
    ) -> Result<u128, String> {
        let loader = Loader {
            http: self.http.clone(),
            router_base: self.router_base.clone(),
            bearer: self.infer_bearer.clone(),
            load_budget: self.load_budget,
            tx: self.tx.clone(),
            loaded: self.loaded.clone(),
            gate: KeyGate::new(self.upstream_ready.clone(), self.ends.clone()),
            instances: self.instances.clone(),
            resident: self.status_source.as_ref().and_then(|s| s.resident()),
            router: self.router_list(),
            stops: self.stops.clone().map(|mut s| {
                s.mark_unchanged(); // only a stop from now on ends this load
                s
            }),
        };
        tokio::spawn(loader.run(profile.to_string(), lock))
            .await
            .unwrap_or_else(|e| {
                Err(format!(
                    "router load failed: the load task ended early: {e}"
                ))
            })
    }
}

impl Loader {
    async fn run(self, profile: String, _serialize: OwnedMutexGuard<()>) -> Result<u128, String> {
        let start = Instant::now();
        self.emit(Event::LoadStarted {
            profile: profile.clone(),
        })
        .await;
        // Reports the end even when this task is dropped mid-load (the daemon is stopping).
        let mut finished = LoadFinishGuard {
            tx: self.tx.clone(),
            profile: profile.clone(),
            outcome: Some(LoadOutcome::Failed("cancelled".into())),
        };
        let epoch = self.resident.as_ref().map(|r| r.epoch());
        // The model is the daemon's own from the moment the load starts, so a reconcile that
        // runs meanwhile does not unload it (REQ-RT-022/AC3).
        let was_ours = self.loaded.as_ref().is_some_and(|l| l.begin(&profile));
        // while the runtime is not `Up` the load stays and sends nothing; it ends with the
        // instance that it asked (REQ-SEC-009, DEC-03)
        let load = self.gate.while_alive(self.warm_load(&profile));
        let done = tokio::select! {
            done = load => done,
            () = operator_stop(self.stops.clone()) => Err("the operator stopped the runtime".to_string()),
        };
        if let Err(e) = done {
            if let Some(l) = &self.loaded {
                l.failed(&profile, was_ours);
            }
            if let Some(r) = &self.resident {
                r.keep_if_listed(&self.router.ready().await);
            }
            finished.outcome = Some(if e.contains("out of memory") {
                LoadOutcome::Oom
            } else {
                LoadOutcome::Failed(e.clone())
            });
            return Err(format!("router load failed: {e}"));
        }
        let load_ms = start.elapsed().as_millis();
        if let Some(l) = &self.loaded {
            l.only(&profile); // `--models-max 1`: the router dropped the one before
        }
        finished.outcome = Some(LoadOutcome::Ok);
        drop(finished);

        match (&self.resident, epoch) {
            (Some(r), Some(epoch)) => r.loaded(epoch, &profile),
            _ => self.emit(Event::ActiveModelSet(profile.clone())).await,
        }
        self.emit(Event::LogLine(format!(
            ">>> ENSURE: [{profile}] resident & warm in {load_ms} ms"
        )))
        .await;
        Ok(load_ms)
    }

    async fn emit(&self, ev: Event) {
        // ignored: send fails only when the event receiver is gone (shutting down), so there is no one left to tell
        let _ = self.tx.send(ev).await;
    }

    /// Trigger the router to autoload+warm a preset by issuing a 1-token request.
    /// The request blocks until the model is loaded and serving, so its return
    /// == "resident and warm". (If your build exposes POST /models/load, swap it
    /// in; this warm-request path is runtime-agnostic.)
    async fn warm_load(&self, preset: &str) -> Result<(), String> {
        let url = format!("{}/v1/chat/completions", self.router_base);
        let body = format!(
            r#"{{"model":"{}","messages":[{{"role":"user","content":"warmup"}}],"max_tokens":1}}"#,
            preset
        );
        let deadline = tokio::time::Instant::now() + self.load_budget;
        self.gate.open_by(deadline).await?;
        let mut req = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .timeout(Duration::from_secs(120));
        if let Some(tok) = &self.bearer {
            req = req.header("Authorization", format!("Bearer {}", tok));
        }
        match req.body(body).send().await {
            Ok(r) if r.status().is_success() => Ok(()),
            // The refusal of a router started with `--no-models-autoload` has no pinned status:
            // see `refuses_autoload`: that answer sends the load to the router's load endpoint.
            Ok(r) if crate::runtime::router::refuses_autoload(r.status()) => {
                let gate = self.gate.clone();
                let gate = match &self.instances {
                    Some(i) => gate.guarded_by(i.main_pid().await),
                    None => gate,
                };
                crate::runtime::router::load_via_router(
                    &self.http,
                    &self.router_base,
                    self.bearer.as_deref(),
                    preset,
                    self.load_budget,
                    &gate,
                )
                .await
                .map_err(|e| format!("router returned {} and {e}", r.status()))
            }
            Ok(r) => Err(format!("router returned {}", r.status())),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Ends at the operator's next stop. An external runtime's (`None`) never comes.
async fn operator_stop(stops: Option<watch::Receiver<u64>>) {
    match stops {
        // a closed channel: the runtime manager is gone too
        Some(mut rx) => drop(rx.changed().await),
        None => std::future::pending().await,
    }
}

/// Sends `LoadFinished` when dropped, whichever way the load ended.
struct LoadFinishGuard {
    tx: mpsc::Sender<Event>,
    profile: String,
    outcome: Option<LoadOutcome>,
}

impl Drop for LoadFinishGuard {
    fn drop(&mut self) {
        if let Some(outcome) = self.outcome.take() {
            // ignored: a full or closed channel means the daemon is overloaded or stopping;
            // Drop cannot await
            let _ = self.tx.try_send(Event::LoadFinished {
                profile: std::mem::take(&mut self.profile),
                outcome,
            });
        }
    }
}
