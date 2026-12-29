//! Which profiles clients may use: `serve = true`, a usable runtime binary and model file
//! (REQ-PROF-010/AC1), and, for a probed runtime, a profile that passes validation
//! (REQ-RT-008). `/v1/models` lists the usable ones; `/v1/status.unavailable` lists the rest
//! with the reason (REQ-PRX-014, REQ-PRX-015/AC2).
use super::ControlApi;
use crate::config::{Check, Profile, RuntimeDef, profile_check};
use crate::error::{ApiError, ErrorCode};
use crate::runtime::capability::CapabilitySet;
use crate::runtime::validate;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What one profile needs to be judged, copied out so the checks can run on the blocking pool.
struct Target {
    id: String,
    model: PathBuf,
    server: Option<PathBuf>,
    /// The profile and the capabilities of its probed runtime; `None` when not judged.
    validation: Option<(Profile, CapabilitySet)>,
    /// The profile's runtime settings, which the validation judges too.
    runtime: Option<RuntimeDef>,
    /// False when an external router owns the files: they are not measured (CR-17).
    judge_files: bool,
}

fn judge(t: Target) -> (String, Check) {
    if !t.judge_files {
        return (t.id, Ok(()));
    }
    let check = profile_check(&t.model, t.server.as_deref()).and_then(|()| {
        t.validation.map_or(Ok(()), |(p, c)| {
            validate::availability(&p, t.runtime.as_ref(), &c)
        })
    });
    (t.id, check)
}

/// A blocking task that did not finish is an error with a reason, never an empty answer.
fn settle<T>(r: Result<T, tokio::task::JoinError>) -> Result<T, String> {
    r.map_err(|e| format!("the availability check of the profiles did not finish: {e}"))
}

impl ControlApi {
    /// The availability of every profile now. A model file can appear or vanish while the
    /// daemon runs, so it is read per request, not once at start.
    pub(crate) async fn profile_checks(&self) -> Result<BTreeMap<String, Check>, String> {
        let targets: Vec<Target> = self
            .profiles
            .snapshot()
            .into_iter()
            .map(|(id, m)| {
                let validation = m
                    .profile
                    .filter(|_| m.files_authoritative)
                    .and_then(|p| self.board.get(&p.runtime).map(|c| (p, c)));
                Target {
                    id,
                    model: m.model.into(),
                    server: m.server,
                    validation,
                    runtime: m.runtime,
                    judge_files: m.files_authoritative,
                }
            })
            .collect();
        settle(tokio::task::spawn_blocking(move || targets.into_iter().map(judge).collect()).await)
    }

    /// `/v1/status.unavailable`: each profile that cannot be used, with the code and the reason.
    pub(super) async fn unavailable(&self) -> Result<Vec<serde_json::Value>, String> {
        Ok(self
            .profile_checks()
            .await?
            .into_iter()
            .filter_map(|(id, c)| {
                c.err()
                    .map(|u| serde_json::json!({ "id": id, "code": u.code, "reason": u.reason }))
            })
            .collect())
    }

    /// A profile with `serve = false` is not offered to clients: every route that takes a
    /// profile from a client refuses it with 404 `MODEL_NOT_FOUND` (REQ-PROF-007/AC1).
    pub(super) fn refuse_unserved(&self, profile: &str) -> Option<ApiError> {
        self.profiles.get(profile).filter(|m| !m.serve).map(|_| {
            ApiError::new(
                ErrorCode::ModelNotFound,
                format!("unknown model '{profile}': the profile is not served (serve = false)"),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::settle;

    /// Verifies: REQ-PRX-015/AC2
    #[tokio::test]
    async fn a_check_that_did_not_finish_is_an_error_not_an_empty_list() {
        let lost = tokio::task::spawn_blocking(|| -> Vec<u8> { panic!("the check died") }).await;
        let e = settle(lost).unwrap_err();
        assert!(e.contains("did not finish"), "{e}");
        assert_eq!(
            settle(Ok::<_, tokio::task::JoinError>(vec![1])).unwrap(),
            [1]
        );
    }
}
