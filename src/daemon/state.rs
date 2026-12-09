//! `daemon_state` (REQ-DMN-007/AC1): the Appendix E machine as a pure transition function.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DaemonState {
    Starting,
    ModelLoading,
    Ready,
    Degraded,
    OomRecovery,
    Crashed,
}

impl DaemonState {
    pub const ALL: [DaemonState; 6] = [
        DaemonState::Starting,
        DaemonState::ModelLoading,
        DaemonState::Ready,
        DaemonState::Degraded,
        DaemonState::OomRecovery,
        DaemonState::Crashed,
    ];
}

/// What happened. The hub turns events into inputs; `next` decides the new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Input {
    /// Listeners are bound and the daemon serves.
    Started,
    LoadBegin,
    LoadOk,
    /// A load ended without an OOM but did not succeed: back to serving what was resident.
    LoadFailed,
    LoadOom,
    /// The OOM fallback starts a new load.
    LoadRetry,
    /// Runtime unhealthy or a non-restartable task failed.
    Degrade,
    Recover,
    Crash,
    /// Operator start after a crash.
    ManualStart,
}

impl Input {
    pub const ALL: [Input; 10] = [
        Input::Started,
        Input::LoadBegin,
        Input::LoadOk,
        Input::LoadFailed,
        Input::LoadOom,
        Input::LoadRetry,
        Input::Degrade,
        Input::Recover,
        Input::Crash,
        Input::ManualStart,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Illegal {
    pub from: DaemonState,
    pub input: Input,
}

impl std::fmt::Display for Illegal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "illegal transition: {:?} on {:?}", self.from, self.input)
    }
}

/// Appendix E. Anything not listed is illegal and leaves the state unchanged at the caller.
pub fn next(s: DaemonState, i: Input) -> Result<DaemonState, Illegal> {
    use DaemonState::*;
    match (s, i) {
        (Starting, Input::Started) => Ok(Ready),
        (Ready, Input::LoadBegin) => Ok(ModelLoading),
        (ModelLoading, Input::LoadOk | Input::LoadFailed) => Ok(Ready),
        (ModelLoading, Input::LoadOom) => Ok(OomRecovery),
        (OomRecovery, Input::LoadRetry) => Ok(ModelLoading),
        (Ready | ModelLoading, Input::Degrade) => Ok(Degraded),
        (Degraded, Input::Recover) => Ok(Ready),
        (Crashed, Input::ManualStart) => Ok(Starting),
        (Starting | ModelLoading | Ready | Degraded | OomRecovery, Input::Crash) => Ok(Crashed),
        _ => Err(Illegal { from: s, input: i }),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::DaemonState::*;
    use super::*;

    fn legal() -> Vec<(DaemonState, Input, DaemonState)> {
        let mut t = vec![
            (Starting, Input::Started, Ready),
            (Ready, Input::LoadBegin, ModelLoading),
            (ModelLoading, Input::LoadOk, Ready),
            (ModelLoading, Input::LoadFailed, Ready),
            (ModelLoading, Input::LoadOom, OomRecovery),
            (OomRecovery, Input::LoadRetry, ModelLoading),
            (Ready, Input::Degrade, Degraded),
            (ModelLoading, Input::Degrade, Degraded),
            (Degraded, Input::Recover, Ready),
            (Crashed, Input::ManualStart, Starting),
        ];
        for s in [Starting, ModelLoading, Ready, Degraded, OomRecovery] {
            t.push((s, Input::Crash, Crashed));
        }
        t
    }

    /// Verifies: REQ-DMN-007/AC1
    #[test]
    fn every_appendix_e_edge_is_allowed() {
        for (from, input, to) in legal() {
            assert_eq!(next(from, input), Ok(to), "{from:?} --{input:?}-->");
        }
    }

    /// Verifies: REQ-DMN-007/AC1
    #[test]
    fn every_other_pair_is_illegal() {
        let table = legal();
        for s in DaemonState::ALL {
            for i in Input::ALL {
                if table.iter().any(|(f, inp, _)| *f == s && *inp == i) {
                    continue;
                }
                assert_eq!(
                    next(s, i),
                    Err(Illegal { from: s, input: i }),
                    "{s:?} on {i:?}"
                );
            }
        }
    }

    /// Verifies: REQ-DMN-007/AC1
    #[test]
    fn states_serialize_as_the_spec_names() {
        let names: Vec<String> = DaemonState::ALL
            .iter()
            .map(|s| {
                serde_json::to_value(s)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            names,
            [
                "STARTING",
                "MODEL_LOADING",
                "READY",
                "DEGRADED",
                "OOM_RECOVERY",
                "CRASHED"
            ]
        );
    }
}
