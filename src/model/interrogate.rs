//! Interrogator metrics from an SSE transcript (REQ-TUI-006, REQ-TUI-007). Measured numbers come
//! only from the runtime's `timings`; otherwise the value is an estimate labeled `est.` or `n/a`.
use crate::events::Event;
use std::path::PathBuf;
use std::time::Instant;
use tokio::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    #[default]
    Unavailable,
    Estimated,
    Measured,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Metrics {
    pub ttft_ms: Option<u128>,
    pub pp_tps: Option<f64>,
    pub tg_tps: Option<f64>,
    pub source: Source,
    pub content_chunks: usize,
}

/// `timings.{prompt_n, prompt_ms, predicted_n, predicted_ms}` → (PP t/s, TG t/s).
pub fn parse_timings(chunk: &serde_json::Value) -> Option<(f64, f64)> {
    let t = chunk.get("timings")?;
    let rate = |n: &str, ms: &str| -> Option<f64> {
        let n = t.get(n)?.as_f64()?;
        let ms = t.get(ms)?.as_f64()?;
        (ms > 0.0).then(|| n / ms * 1000.0)
    };
    Some((
        rate("prompt_n", "prompt_ms")?,
        rate("predicted_n", "predicted_ms")?,
    ))
}

pub fn metrics_from_transcript(
    transcript: &str,
    ttft_ms: Option<u128>,
    gen_elapsed_ms: Option<u128>,
) -> Metrics {
    let mut m = Metrics {
        ttft_ms,
        ..Default::default()
    };
    let mut measured = None;
    for data in transcript
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|d| *d != "[DONE]")
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        if v["choices"][0]["delta"]
            .get("content")
            .and_then(|c| c.as_str())
            .is_some()
        {
            m.content_chunks += 1;
        }
        if let Some(t) = parse_timings(&v) {
            measured = Some(t);
        }
    }
    match (measured, gen_elapsed_ms) {
        (Some((pp, tg)), _) => {
            m.pp_tps = Some(pp);
            m.tg_tps = Some(tg);
            m.source = Source::Measured;
        }
        (None, Some(ms)) if ms > 0 && m.content_chunks > 0 => {
            m.tg_tps = Some(m.content_chunks as f64 / ms as f64 * 1000.0);
            m.source = Source::Estimated;
        }
        _ => {}
    }
    m
}

/// Display strings for the deck: never `0` for an unmeasured value (INV-18).
pub fn render(m: &Metrics) -> (String, String, String) {
    let ttft = m
        .ttft_ms
        .map_or("TTFT: n/a".to_string(), |t| format!("TTFT: {t}ms"));
    let suffix = if m.source == Source::Estimated {
        " (est.)"
    } else {
        ""
    };
    let pp = m
        .pp_tps
        .map_or("PP: n/a".to_string(), |v| format!("PP: {v:.1} t/s{suffix}"));
    let tg = m
        .tg_tps
        .map_or("TG: n/a".to_string(), |v| format!("TG: {v:.1} t/s{suffix}"));
    (ttft, pp, tg)
}

/// `$XDG_STATE_HOME/saltnitor/history`, else `~/.local/state/saltnitor/history` (REQ-TUI-007/AC3).
pub fn history_path(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match env("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        Some(s) => PathBuf::from(s).join("saltnitor/history"),
        None => {
            PathBuf::from(env("HOME").unwrap_or_default()).join(".local/state/saltnitor/history")
        }
    }
}

/// Write the console history, creating its directory. `Err` is the operator-facing reason
/// (REQ-ERR-005/AC1): a history that cannot be saved must not vanish silently.
pub fn save_history(path: &std::path::Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create history directory {}: {e}", dir.display()))?;
    }
    std::fs::write(path, content)
        .map_err(|e| format!("cannot write history {}: {e}", path.display()))
}

/// The strike failed before or instead of a normal answer: tell the operator why (an
/// `Event::Error` for the status line and log) and close the deck with `status` (INV-18).
async fn fail(tx: &Sender<Event>, message: String, status: &str) {
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx
        .send(Event::Error {
            source: "interrogator".into(),
            message,
        })
        .await;
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx
        .send(Event::ApiStreamEnd {
            metrics: Metrics::default(),
            status: status.to_string(),
        })
        .await;
}

/// `error.code: error.message` from an error envelope, else the first part of the raw body.
fn describe_error_body(status: reqwest::StatusCode, body: &[u8]) -> String {
    let envelope = serde_json::from_slice::<serde_json::Value>(body).ok();
    let field = |k: &str| {
        envelope
            .as_ref()
            .and_then(|v| v["error"][k].as_str())
            .map(str::to_string)
    };
    match (field("code"), field("message")) {
        (Some(code), Some(message)) => format!("{status}: {code}: {message}"),
        (None, Some(message)) => format!("{status}: {message}"),
        _ => {
            let text = String::from_utf8_lossy(body);
            let text = text.trim();
            if text.is_empty() {
                format!("{status} with an empty body")
            } else {
                format!("{status}: {}", text.chars().take(200).collect::<String>())
            }
        }
    }
}

/// Fire one streamed request at Saltnitor's own endpoint with the client key (REQ-TUI-007/AC1),
/// forwarding tokens as events. TTFT is measured client-side at the first body chunk.
pub async fn strike(control_port: u16, bearer: Option<String>, payload: String, tx: Sender<Event>) {
    let start = Instant::now();
    let url = format!("http://127.0.0.1:{control_port}/v1/chat/completions");
    let mut body: serde_json::Value = match serde_json::from_str(&payload) {
        Ok(v) => v,
        Err(e) => {
            fail(&tx, format!("payload is not valid JSON: {e}"), "n/a").await;
            return;
        }
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("stream".to_string(), serde_json::json!(true));
        obj.insert("timings_per_token".to_string(), serde_json::json!(true));
    }
    let mut req = reqwest::Client::new()
        .post(&url)
        .header("Content-Type", "application/json");
    if let Some(b) = bearer {
        req = req.header("Authorization", format!("Bearer {b}"));
    }
    let mut res = match req.body(body.to_string()).send().await {
        Ok(r) => r,
        Err(e) => {
            fail(
                &tx,
                format!("cannot reach saltnitor on port {control_port}: {e}"),
                "n/a",
            )
            .await;
            return;
        }
    };
    let http_status = res.status();
    let status = http_status.to_string();
    if !http_status.is_success() {
        let body = res.bytes().await.unwrap_or_default();
        fail(&tx, describe_error_body(http_status, &body), &status).await;
        return;
    }
    let (mut ttft, mut first_at) = (None, None);
    let mut transcript = String::new();
    let mut buffer = String::new();
    let mut aborted = None;
    loop {
        let chunk = match res.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => {
                aborted = Some(e);
                break;
            }
        };
        if first_at.is_none() {
            let t = start.elapsed().as_millis();
            ttft = Some(t);
            first_at = Some(Instant::now());
            // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
            let _ = tx.send(Event::ApiStreamStart { ttft_ms: t }).await;
        }
        let text = String::from_utf8_lossy(&chunk);
        transcript.push_str(&text);
        buffer.push_str(&text);
        while let Some(idx) = buffer.find('\n') {
            let line: String = buffer.drain(..=idx).collect();
            let Some(data) = line.trim().strip_prefix("data: ") else {
                continue;
            };
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(data)
                && let Some(content) = json["choices"][0]["delta"]["content"].as_str()
            {
                // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
                let _ = tx
                    .send(Event::ApiStreamChunk(content.replace('\n', " ⏎ ")))
                    .await;
            }
        }
    }
    let elapsed = first_at.map(|t| t.elapsed().as_millis());
    let metrics = metrics_from_transcript(&transcript, ttft, elapsed);
    let status = if let Some(e) = aborted {
        // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
        let _ = tx
            .send(Event::Error {
                source: "interrogator".into(),
                message: format!("stream aborted before the end: {e}"),
            })
            .await;
        format!("{status} aborted")
    } else {
        status
    };
    // ignored: send fails only when the event receiver is gone (UI shut down), so there is no one left to tell
    let _ = tx.send(Event::ApiStreamEnd { metrics, status }).await;
}
