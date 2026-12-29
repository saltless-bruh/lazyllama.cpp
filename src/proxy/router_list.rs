//! What the router lists as READY: `status.value == "loaded"` in every entry (the captured
//! router format; the legacy `"status": "loaded"` string is read too). Appendix E maps the
//! other values in `runtime::router` (BD-32).
use std::time::Duration;

use super::{ControlApi, KeyGate};

pub(super) struct RouterList {
    http: reqwest::Client,
    url: String,
    bearer: Option<String>,
    gate: KeyGate,
}

impl ControlApi {
    /// What the router lists as READY now.
    pub(crate) async fn router_ready(&self) -> Vec<String> {
        self.router_list().ready().await
    }

    pub(super) fn router_list(&self) -> RouterList {
        RouterList {
            http: self.http.clone(),
            url: format!("{}/v1/models", self.router_base),
            bearer: self.infer_bearer.clone(),
            gate: KeyGate::new(self.upstream_ready.clone(), None),
        }
    }
}

impl RouterList {
    /// Empty when the router cannot be asked: nothing is then shown to be loaded. The key is
    /// not sent to a runtime that is not `Up` (REQ-SEC-009).
    pub(super) async fn ready(&self) -> Vec<String> {
        if self
            .gate
            .open_by(tokio::time::Instant::now())
            .await
            .is_err()
        {
            return vec![];
        }
        let mut req = self
            .http
            .get(&self.url)
            .timeout(Duration::from_millis(1500));
        if let Some(tok) = &self.bearer {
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
}
