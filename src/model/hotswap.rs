//! The TUI hot-swap's direct call to the raw router. It is a different hop from the interrogator
//! (which goes through LazyLlama with the *client* key): the router wants its own `--api-key`
//! (`infer_bearer`), and no credential ever leaves the machine (INV-06, REQ-SEC-012/AC1).
use std::net::IpAddr;
use std::time::Duration;

use crate::proxy::KeyGate;

/// How long a warm-up load may take before the TUI gives up on it.
const WARM_LOAD_TIMEOUT: Duration = Duration::from_secs(120);

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    h.eq_ignore_ascii_case("localhost") || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The bearer for the direct router call: the router's own key (`infer_bearer`), only when the
/// operator enabled it and only for a loopback router.
pub fn direct_router_bearer(
    host: &str,
    enabled: bool,
    infer_bearer: Option<&str>,
) -> Option<String> {
    infer_bearer
        .filter(|_| enabled && is_loopback_host(host))
        .map(str::to_string)
}

/// `warm_load`, recording the model in `loaded` as the daemon's own (REQ-RT-022/AC3): from the
/// start of the load, so a reconcile that runs meanwhile does not unload it. After a failure
/// the model is forgotten only if it was not ours before: a failed swap to the resident model
/// must not make it look foreign. `gate`: of the runtime that is asked (see `KeyGate`).
pub async fn warm_load_registered(
    host: &str,
    port: u16,
    bearer: Option<String>,
    model: &str,
    loaded: Option<&crate::runtime::router::LoadedModels>,
    gate: KeyGate,
) -> Result<(), String> {
    let was_ours = loaded.is_some_and(|l| l.begin(model));
    let result = gate
        .while_alive(warm_load_through(host, port, bearer, model, &gate))
        .await;
    if let Some(l) = loaded {
        match &result {
            Ok(()) => l.only(model),
            Err(_) => l.failed(model, was_ours),
        }
    }
    result
}

/// Warm-load `model` by name through the raw router (`max_tokens = 1`). A router started with
/// `--no-models-autoload` refuses that request for a model that is not loaded: an answer for
/// which `refuses_autoload` holds then sends the load to the router's load endpoint
/// (REQ-RT-022/AC1). Any other non-2xx answer is an error.
pub async fn warm_load(
    host: &str,
    port: u16,
    bearer: Option<String>,
    model: &str,
) -> Result<(), String> {
    warm_load_through(host, port, bearer, model, &KeyGate::default()).await
}

/// `warm_load` of a runtime whose `gate` says when the key may be sent.
async fn warm_load_through(
    host: &str,
    port: u16,
    bearer: Option<String>,
    model: &str,
    gate: &KeyGate,
) -> Result<(), String> {
    gate.open_by(tokio::time::Instant::now() + WARM_LOAD_TIMEOUT)
        .await?;
    let payload = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "warmup"}],
        "max_tokens": 1,
    });
    let url = format!("http://{host}:{port}/v1/chat/completions");
    // no proxy from the environment: it would see the router's key (REQ-SEC-012)
    let http = crate::runtime::health::loopback_client()
        .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
    let mut req = http.post(url).timeout(WARM_LOAD_TIMEOUT).json(&payload);
    let bearer_ref = bearer.clone();
    if let Some(b) = bearer {
        req = req.bearer_auth(b);
    }
    match req.send().await {
        Ok(res) if res.status().is_success() => Ok(()),
        Ok(res) if crate::runtime::router::refuses_autoload(res.status()) => {
            let status = res.status();
            let base = format!("http://{host}:{port}");
            let budget = Duration::from_millis(crate::config::MODEL_LOAD_MS);
            crate::runtime::router::load_via_router(
                &http,
                &base,
                bearer_ref.as_deref(),
                model,
                budget,
                gate,
            )
            .await
            .map_err(|e| format!("router returned {status} and {e}"))
        }
        Ok(res) => Err(format!("router returned {}", res.status())),
        Err(e) if e.is_timeout() => Err("router did not answer in time".to_string()),
        Err(_) => Err("router did not respond".to_string()),
    }
}
