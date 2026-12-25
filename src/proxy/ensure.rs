//! Ensure-resident core: router residency check, warm load, oracle gate, progress stages and the
//! request/response/outcome types (extracted from `control_api` in T2.3).
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::ControlApi;
use crate::events::{Event, LoadOutcome};
use crate::model::oracle::{OomInfo, basename, round1};
use crate::telemetry::nvidia_smi::{vram_total_gb, vram_used_gb};
use crate::telemetry::system::free_ram_gb;

impl ControlApi {
    /// Which preset names the router currently reports as loaded: `status.value == "loaded"`
    /// in every entry (the captured router format; the legacy `"status": "loaded"` string is
    /// read too). Appendix E maps the other values in `runtime::router` (BD-32).
    async fn router_loaded(&self) -> Vec<String> {
        let url = format!("{}/v1/models", self.router_base);
        let mut req = self.http.get(&url).timeout(Duration::from_millis(1500));
        if let Some(tok) = &self.infer_bearer {
            req = req.bearer_auth(tok); // a keyed router answers /v1/models only with its key
        }
        let Ok(r) = req.send().await else {
            return vec![];
        };
        let Ok(v) = r.json::<serde_json::Value>().await else {
            return vec![];
        };
        crate::runtime::router::ready_ids(&v)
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
        if let Some(tok) = &self.infer_bearer {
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
                    self.infer_bearer.as_deref(),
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

    /// Ensure `profile` is the resident model. Idempotent. The core entry point
    /// behind Saltcode's `ensure_resident()`.
    pub async fn ensure(&self, req: EnsureRequest, sink: &ProgressSink) -> EnsureOutcome {
        self.ensure_inner(req, sink, None).await
    }

    /// `ensure` for a request that goes on to stream from the main runtime. The returned guard
    /// is taken while the ensure lock is held, so a switch that holds the lock sees either no
    /// request or a counted one, never a request in between (REQ-RT-010/AC1).
    pub async fn ensure_streaming(
        &self,
        req: EnsureRequest,
        sink: &ProgressSink,
    ) -> (EnsureOutcome, Option<super::InFlightGuard>) {
        let mut guard = None;
        let outcome = self.ensure_inner(req, sink, Some(&mut guard)).await;
        (outcome, guard)
    }

    /// Wait for the upstream and for the ensure lock (one ensure at a time), counted as queued.
    /// A stream is counted as active from here on, while the lock still keeps a switch out.
    async fn take_turn(
        &self,
        hold: Option<&mut Option<super::InFlightGuard>>,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, String> {
        let _queued = self.in_flight.queue();
        self.wait_upstream().await?;
        let lock = self.ensure_lock.lock().await;
        if let Some(slot) = hold {
            *slot = Some(self.in_flight.enter());
        }
        Ok(lock)
    }

    async fn ensure_inner(
        &self,
        req: EnsureRequest,
        sink: &ProgressSink,
        hold: Option<&mut Option<super::InFlightGuard>>,
    ) -> EnsureOutcome {
        let prof = match self.profiles.get(&req.profile) {
            Some(p) => p,
            None => return EnsureOutcome::Bad(format!("unknown profile '{}'", req.profile)),
        };
        let gguf = basename(&prof.model); // used for the oracle footprint + log; router id is the section name
        sink.emit(Stage::Received {
            profile: req.profile.clone(),
            model: req.profile.clone(),
        })
        .await;

        let _serialize = match self.take_turn(hold).await {
            Ok(lock) => lock,
            Err(e) => return EnsureOutcome::Err(e),
        };

        // idempotency — is this preset already loaded? The router reports SECTION NAMES
        // (A_STD / A_FOCUS / B) as model ids, so compare against the requested profile.
        if self.router_loaded().await.iter().any(|m| m == &req.profile) {
            if let Some(l) = &self.loaded {
                l.add(&req.profile); // served by the daemon: not foreign
            }
            return EnsureOutcome::AlreadyResident {
                model: req.profile.clone(),
                endpoint: self.infer_endpoint(),
            };
        }

        // oracle gate (skippable with force) — footprint derived from the gguf in [profiles]
        let est_vram = match self.oracle(&prof).await {
            Ok((v, _)) => {
                sink.emit(Stage::OracleOk {
                    vram_estimate_gb: v,
                })
                .await;
                Some(v)
            }
            Err(info) => {
                if !req.force.unwrap_or(false) {
                    return EnsureOutcome::Oom(info);
                }
                self.log(">>> ENSURE: oracle predicted tight fit, FORCED by request")
                    .await;
                Some(info.need_vram_gb)
            }
        };

        // trigger autoload + warm (blocks until resident); router auto-evicts incumbent
        sink.emit(Stage::Loading {
            model: req.profile.clone(),
        })
        .await;
        self.log(format!(
            ">>> ENSURE: loading preset [{}] ({})",
            req.profile, gguf
        ))
        .await;
        let start = Instant::now();
        self.emit(Event::LoadStarted {
            profile: req.profile.clone(),
        })
        .await;
        // Reports the end even when the request future is dropped mid-load (client gone).
        let mut finished = LoadFinishGuard {
            tx: self.tx.clone(),
            profile: req.profile.clone(),
            outcome: Some(LoadOutcome::Failed(
                "cancelled: the client went away".into(),
            )),
        };
        // The model is the daemon's own from the moment the load starts, so a reconcile that
        // runs meanwhile does not unload it (REQ-RT-022/AC3).
        let was_ours = self.loaded.as_ref().is_some_and(|l| l.begin(&req.profile));
        if let Err(e) = self.warm_load(&req.profile).await {
            if let Some(l) = &self.loaded {
                l.failed(&req.profile, was_ours);
            }
            finished.outcome = Some(if e.to_string().contains("out of memory") {
                LoadOutcome::Oom
            } else {
                LoadOutcome::Failed(e.to_string())
            });
            return EnsureOutcome::Err(format!("router load failed: {}", e));
        }
        let load_ms = start.elapsed().as_millis();
        if let Some(l) = &self.loaded {
            l.only(&req.profile); // `--models-max 1`: the router dropped the one before
        }
        finished.outcome = Some(LoadOutcome::Ok);
        drop(finished);

        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = self
            .tx
            .send(Event::ActiveModelSet(req.profile.clone()))
            .await;
        self.log(format!(
            ">>> ENSURE: [{}] resident & warm in {} ms",
            req.profile, load_ms
        ))
        .await;
        EnsureOutcome::Loaded {
            model: req.profile.clone(),
            endpoint: self.infer_endpoint(),
            load_ms,
            vram_estimate_gb: est_vram,
        }
    }

    pub async fn status(&self) -> StatusOut {
        StatusOut {
            resident_models: self.router_loaded().await,
            endpoint: self.infer_endpoint(),
            vram_used_gb: round1(vram_used_gb().await),
            vram_total_gb: round1(vram_total_gb().await),
            ram_free_gb: round1(free_ram_gb().await),
            profiles: self.profiles.snapshot().into_keys().collect(),
        }
    }
}

// ───────────────────────── progress (shared by JSON + SSE paths) ─────────────────────────
pub enum ProgressSink {
    None,
    Chan(mpsc::Sender<Stage>),
}
impl ProgressSink {
    pub(super) async fn emit(&self, s: Stage) {
        if let ProgressSink::Chan(tx) = self {
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx.send(s).await;
        }
    }
}

#[derive(Serialize, Clone)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Received {
        profile: String,
        model: String,
    },
    OracleOk {
        vram_estimate_gb: f64,
    },
    Loading {
        model: String,
    },
    Done {
        status: String,
        model: String,
        endpoint: String,
        load_ms: Option<u128>,
        vram_estimate_gb: Option<f64>,
    },
    Oom {
        detail: String,
    },
    Error {
        detail: String,
    },
}
impl Stage {
    pub(super) fn from_outcome(o: EnsureOutcome) -> Self {
        match o {
            EnsureOutcome::Loaded {
                model,
                endpoint,
                load_ms,
                vram_estimate_gb,
            } => Stage::Done {
                status: "loaded".into(),
                model,
                endpoint,
                load_ms: Some(load_ms),
                vram_estimate_gb,
            },
            EnsureOutcome::AlreadyResident { model, endpoint } => Stage::Done {
                status: "already_resident".into(),
                model,
                endpoint,
                load_ms: None,
                vram_estimate_gb: None,
            },
            EnsureOutcome::Oom(i) => Stage::Oom {
                detail: format!(
                    "need ~{:.1}GB VRAM (have {:.1}) / ~{:.1}GB RAM (have {:.1}); pass force=true",
                    i.need_vram_gb, i.total_vram_gb, i.need_ram_gb, i.total_ram_gb
                ),
            },
            EnsureOutcome::Bad(e) | EnsureOutcome::Err(e) => Stage::Error { detail: e },
        }
    }
}

// ───────────────────────── HTTP types ─────────────────────────
#[derive(Deserialize, Default)]
pub struct EnsureRequest {
    pub profile: String,
    pub force: Option<bool>,
}

#[derive(Serialize)]
pub struct EnsureResponse {
    pub status: String, // loaded | already_resident | oom_rejected | bad_request | error
    pub model: String,
    pub endpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vram_estimate_gb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize)]
pub struct StatusOut {
    pub resident_models: Vec<String>,
    pub endpoint: String,
    pub vram_used_gb: f64,
    pub vram_total_gb: f64,
    pub ram_free_gb: f64,
    pub profiles: Vec<String>,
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

pub enum EnsureOutcome {
    Loaded {
        model: String,
        endpoint: String,
        load_ms: u128,
        vram_estimate_gb: Option<f64>,
    },
    AlreadyResident {
        model: String,
        endpoint: String,
    },
    Oom(OomInfo),
    Bad(String),
    Err(String),
}
#[cfg(test)]
mod tests {
    // tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use serde_json::json;

    /// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
    #[test]
    fn stage_from_outcome_builds_the_terminal_frame() {
        let v = |o| serde_json::to_value(Stage::from_outcome(o)).unwrap();
        assert_eq!(
            v(EnsureOutcome::Loaded {
                model: "A".into(),
                endpoint: "http://x/v1".into(),
                load_ms: 1234,
                vram_estimate_gb: Some(4.7)
            }),
            json!({"stage": "done", "status": "loaded", "model": "A", "endpoint": "http://x/v1", "load_ms": 1234, "vram_estimate_gb": 4.7})
        );
        assert_eq!(
            v(EnsureOutcome::AlreadyResident {
                model: "A".into(),
                endpoint: "http://x/v1".into()
            }),
            json!({"stage": "done", "status": "already_resident", "model": "A", "endpoint": "http://x/v1", "load_ms": null, "vram_estimate_gb": null})
        );
        assert_eq!(
            v(EnsureOutcome::Oom(OomInfo {
                need_vram_gb: 1.0,
                total_vram_gb: 2.0,
                need_ram_gb: 3.0,
                total_ram_gb: 4.0
            })),
            json!({"stage": "oom", "detail": "need ~1.0GB VRAM (have 2.0) / ~3.0GB RAM (have 4.0); pass force=true"})
        );
        assert_eq!(
            v(EnsureOutcome::Bad("x".into())),
            json!({"stage": "error", "detail": "x"})
        );
        assert_eq!(
            v(EnsureOutcome::Err("y".into())),
            json!({"stage": "error", "detail": "y"})
        );
    }
}
