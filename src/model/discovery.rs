//! Background model discovery: polls the router's `/v1/models` every 5 s.
use crate::events::Event;
use crate::proxy::UpstreamState;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// Task D: ping the router's model manifest endpoint and publish the model ids.
pub fn spawn_models_poller(
    tx: mpsc::Sender<Event>,
    host: String,
    port: u16,
    bearer: Option<String>,
    ready: Option<watch::Receiver<UpstreamState>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // The router is local: never through a proxy from the environment.
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_default();
        loop {
            // Managed mode: the key goes only to a listener that is shown to be the runtime's
            // own (REQ-SEC-009).
            if ready
                .as_ref()
                .is_some_and(|rx| *rx.borrow() != UpstreamState::Up)
            {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            // Ping the router's model manifest endpoint dynamically
            let url = format!("http://{}:{}/v1/models", host, port);
            let mut req = client.get(&url);
            if let Some(b) = &bearer {
                req = req.bearer_auth(b);
            }
            if let Ok(res) = req.send().await
                && let Ok(json) = res.json::<serde_json::Value>().await
                && let Some(data) = json.get("data").and_then(|d| d.as_array())
            {
                let models: Vec<String> = data
                    .iter()
                    .filter_map(|m| {
                        m.get("id")
                            .and_then(|id| id.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect();

                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx.send(Event::ModelsFetched(models)).await;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
}
