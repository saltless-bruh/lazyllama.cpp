//! The load itself (DEC-03): the warm-up request and the bookkeeping around it, in a task that
//! holds the ensure lock. A client that goes away drops its handler, not this task, so the lock
//! is held for as long as the router loads.
use std::time::{Duration, Instant};

use tokio::sync::{OwnedMutexGuard, mpsc, watch};

use super::{ControlApi, UpstreamState};
use crate::events::{Event, LoadOutcome};

/// What a load needs of the `ControlApi`, owned by the task.
struct Loader {
    http: reqwest::Client,
    router_base: String,
    bearer: Option<String>,
    load_budget: Duration,
    tx: mpsc::Sender<Event>,
    loaded: Option<crate::runtime::router::LoadedModels>,
    ready: Option<watch::Receiver<UpstreamState>>,
    stops: Option<watch::Receiver<u64>>,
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
            ready: self.upstream_ready.clone(),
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
        // The model is the daemon's own from the moment the load starts, so a reconcile that
        // runs meanwhile does not unload it (REQ-RT-022/AC3).
        let was_ours = self.loaded.as_ref().is_some_and(|l| l.begin(&profile));
        // Nothing but the load's own budget would end a poll of a router that is gone.
        let up = self
            .ready
            .as_ref()
            .is_none_or(|rx| *rx.borrow() == UpstreamState::Up);
        let done = tokio::select! {
            biased;
            // nothing is sent to a port that is not shown to be the runtime's (REQ-SEC-009)
            () = std::future::ready(()), if !up => Err("the runtime is not running".to_string()),
            done = self.warm_load(&profile) => done,
            why = runtime_gone(self.ready.clone(), self.stops.clone()) => Err(why.to_string()),
        };
        if let Err(e) = done {
            if let Some(l) = &self.loaded {
                l.failed(&profile, was_ours);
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

        self.emit(Event::ActiveModelSet(profile.clone())).await;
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
                crate::runtime::router::load_via_router(
                    &self.http,
                    &self.router_base,
                    self.bearer.as_deref(),
                    preset,
                    self.load_budget,
                )
                .await
                .map_err(|e| format!("router returned {} and {e}", r.status()))
            }
            Ok(r) => Err(format!("router returned {}", r.status())),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Ends when the managed runtime goes down or the operator stops it. An external runtime
/// (neither is known) never ends it.
async fn runtime_gone(
    ready: Option<watch::Receiver<UpstreamState>>,
    stops: Option<watch::Receiver<u64>>,
) -> &'static str {
    let down = async {
        match ready {
            // a closed channel: the runtime manager is gone too
            Some(mut rx) => drop(rx.wait_for(|s| *s == UpstreamState::Down).await),
            None => std::future::pending().await,
        }
    };
    let stopped = async {
        match stops {
            Some(mut rx) => drop(rx.changed().await),
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = down => "the runtime went down",
        () = stopped => "the operator stopped the runtime",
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
