//! Ensure-resident core: router residency check, warm load, oracle gate, progress stages and the
//! request/response/outcome types (extracted from `control_api` in T2.3).
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedMutexGuard, mpsc};

use super::{ControlApi, UpstreamState};
use crate::error::ApiError;
use crate::model::oracle::{OomInfo, basename, round1};
use crate::telemetry::nvidia_smi::{vram_total_gb, vram_used_gb};
use crate::telemetry::system::free_ram_gb;

impl ControlApi {
    /// Which preset names the router reports as loaded now; none while it is not `Up`.
    async fn router_loaded(&self) -> Vec<String> {
        if !self.upstream_up() {
            return vec![];
        }
        self.router_list().ready().await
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

    /// Wait for the ensure lock (one ensure at a time) with an upstream that runs, counted as
    /// queued. The state is read under the lock, so that it is read after a change that held it:
    /// a request behind a switch or a validation waits for it. The lock is not held while the
    /// runtime starts, up to `model_load_ms` for each start and twice that for all of them: a
    /// switch can then replace a start that hangs.
    async fn take_turn(&self) -> Result<OwnedMutexGuard<()>, String> {
        let _queued = self.in_flight.queue();
        let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
        // each start of the runtime has `budget`; all the waits of one request have twice that
        let mut waited = Duration::ZERO;
        let lock = loop {
            let lock = self.ensure_lock.clone().lock_owned().await;
            match self.upstream_state() {
                None | Some(UpstreamState::Up) => break lock,
                Some(UpstreamState::Down) if self.starts_on_request() => break lock,
                Some(UpstreamState::Down) => return Err(super::NOT_RUNNING.into()),
                Some(UpstreamState::Starting) => drop(lock),
            }
            let left = (2 * budget).saturating_sub(waited).min(budget);
            let began = tokio::time::Instant::now();
            self.wait_while_starting(began + left).await?;
            waited += began.elapsed();
        };
        Ok(lock)
    }

    async fn ensure_inner(
        &self,
        req: EnsureRequest,
        sink: &ProgressSink,
        hold: Option<&mut Option<super::InFlightGuard>>,
    ) -> EnsureOutcome {
        // Until the load starts, a client that leaves ends the request: it gives up its place
        // in the queue or the lock, and nothing is loaded.
        let turn = tokio::select! {
            biased;
            () = sink.closed() => {
                return EnsureOutcome::Err("cancelled: the client went away".into());
            }
            turn = self.turn_to_load(&req, sink, hold) => turn,
        };
        let (lock, est_vram) = match turn {
            Ok(t) => t,
            Err(done) => return done,
        };
        match self.load(&req.profile, lock).await {
            Ok(load_ms) => EnsureOutcome::Loaded {
                model: req.profile.clone(),
                endpoint: self.infer_endpoint(),
                load_ms,
                vram_estimate_gb: est_vram,
            },
            Err(e) => EnsureOutcome::Err(e),
        }
    }

    /// Count the request's stream as active, while the lock still keeps a switch out.
    fn count_stream(&self, hold: Option<&mut Option<super::InFlightGuard>>) {
        if let Some(slot) = hold {
            *slot = Some(self.in_flight.enter());
        }
    }

    /// Everything before the load: the ensure lock, the residency check and the oracle. `Ok`:
    /// the profile is to be loaded under this lock. `Err`: the request ends here.
    async fn turn_to_load(
        &self,
        req: &EnsureRequest,
        sink: &ProgressSink,
        hold: Option<&mut Option<super::InFlightGuard>>,
    ) -> Result<(OwnedMutexGuard<()>, Option<f64>), EnsureOutcome> {
        let prof = match self.profiles.get(&req.profile) {
            Some(p) => p,
            None => {
                return Err(EnsureOutcome::Bad(format!(
                    "unknown profile '{}'",
                    req.profile
                )));
            }
        };
        let gguf = basename(&prof.model); // used for the oracle footprint + log; router id is the section name
        sink.emit(Stage::Received {
            profile: req.profile.clone(),
            model: req.profile.clone(),
        })
        .await;

        let lock = self.take_turn().await.map_err(EnsureOutcome::Err)?;

        let resident = self.status_source.as_ref().and_then(|s| s.resident());
        let epoch = resident.as_ref().map(|r| r.epoch());
        // idempotency — is this preset already loaded? The router reports SECTION NAMES
        // (A_STD / A_FOCUS / B) as model ids, so compare against the requested profile.
        if !self.holds_another_model(&req.profile).await
            && self.router_loaded().await.iter().any(|m| m == &req.profile)
        {
            if let Some(l) = &self.loaded {
                l.add(&req.profile); // served by the daemon: not foreign
            }
            if let (Some(r), Some(epoch)) = (&resident, epoch) {
                r.found(epoch, &req.profile);
            }
            self.count_stream(hold);
            return Err(EnsureOutcome::AlreadyResident {
                model: req.profile.clone(),
                endpoint: self.infer_endpoint(),
            });
        }

        let group = self
            .group_change(&req.profile)
            .await
            .map_err(EnsureOutcome::Refused)?;
        // a stop that ended the wait for this request's start: nothing will start the runtime
        let down = matches!(self.upstream_state(), Some(UpstreamState::Down));
        if group.is_none() && down && !self.starts_on_request() {
            return Err(EnsureOutcome::Err(super::NOT_RUNNING.into()));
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
                    return Err(EnsureOutcome::Oom(info));
                }
                self.log(">>> ENSURE: oracle predicted tight fit, FORCED by request")
                    .await;
                Some(info.need_vram_gb)
            }
        };

        let lock = self
            .change_group(group, lock)
            .await
            .map_err(EnsureOutcome::Refused)?;
        self.count_stream(hold);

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
        Ok((lock, est_vram))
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

    /// Ends when nobody reads the progress any more. `None` has no reader to lose.
    async fn closed(&self) {
        match self {
            ProgressSink::Chan(tx) => tx.closed().await,
            ProgressSink::None => std::future::pending().await,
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
            EnsureOutcome::Refused(e) => Stage::Error {
                detail: e.to_string(),
            },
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
    /// Refused or failed with its own code, as the switch path gives it.
    Refused(ApiError),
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
