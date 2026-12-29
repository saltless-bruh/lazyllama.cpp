//! Loading and unloading a model on the main instance (REQ-RT-017).
use super::instances::{Instances, LoadError, LoadPath};
use std::sync::Arc;

impl Instances {
    /// `NativeApi`: `POST /models/load {"model": id}`. `WarmRequest`: a 1-token chat request,
    /// which makes the runtime load the model.
    pub async fn load_model(&self, id: &str, via: LoadPath) -> Result<(), LoadError> {
        // with no router the server answers for any model name with the one it holds
        if let Some(runs) = self.single_model().await.filter(|m| m != id) {
            return Err(LoadError::Request(format!(
                "the runtime has no router and serves {runs:?}: it cannot load {id:?}"
            )));
        }
        let result = match via {
            LoadPath::NativeApi => {
                self.post("/models/load", serde_json::json!({ "model": id }))
                    .await
            }
            LoadPath::WarmRequest => {
                let body = serde_json::json!({
                    "model": id,
                    "max_tokens": 1,
                    "stream": false,
                    "messages": [{ "role": "user", "content": "." }],
                });
                self.post("/v1/chat/completions", body).await
            }
        };
        if result.is_ok() {
            // The router runs with `--models-max 1`: this model replaced any other.
            self.loaded_by_us.only(id);
        }
        result
    }

    /// `NativeApi`: `POST /models/unload {"model": id}`. `WarmRequest` has no unload call: the
    /// main instance restarts with no profile, which unloads whatever it held.
    pub async fn unload_model(self: &Arc<Self>, id: &str, via: LoadPath) -> Result<(), LoadError> {
        match via {
            LoadPath::NativeApi => {
                self.post("/models/unload", serde_json::json!({ "model": id }))
                    .await?;
                self.loaded_by_us.remove(id);
                Ok(())
            }
            LoadPath::WarmRequest => {
                let current = self.current_unit().await.ok_or(LoadError::NotRunning)?;
                let bare = self.unit_for(&current.runtime, None)?;
                self.restart_main(bare).await?;
                Ok(())
            }
        }
    }

    pub(super) async fn post(&self, path: &str, body: serde_json::Value) -> Result<(), LoadError> {
        self.main_pid().await.ok_or(LoadError::NotRunning)?;
        let port = self.keyed_port().map_err(LoadError::Request)?;
        let r = self
            .http
            .post(format!("http://127.0.0.1:{port}{path}"))
            .bearer_auth(&self.main_cfg.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| LoadError::Request(e.to_string()))?;
        let status = r.status();
        if status.is_success() {
            return Ok(());
        }
        Err(LoadError::Status {
            status: status.as_u16(),
            body: r.text().await.unwrap_or_default(),
        })
    }
}
