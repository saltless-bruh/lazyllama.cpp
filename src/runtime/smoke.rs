//! The protocol smoke test of a runtime (REQ-RT-012/AC1): one streamed chat completion that
//! answers 200 with a well-formed SSE body, at least one non-empty delta and `[DONE]`. The
//! text itself is never judged (INV-01).
use serde_json::Value;
use std::time::Duration;

/// The bounds of the chat: the daemon's own upstream time-outs and body limit.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub first_byte: Duration,
    pub idle: Duration,
    /// The whole answer: a stream that stays busy is not waited for without end.
    pub total: Duration,
    pub max_body: u64,
}

pub(super) async fn chat(
    http: &reqwest::Client,
    port: u16,
    key: &str,
    model: &str,
    limits: Limits,
) -> Result<String, String> {
    tokio::time::timeout(limits.total, stream(http, port, key, model, limits))
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the chat did not finish within {} ms",
                limits.total.as_millis()
            ))
        })
}

async fn stream(
    http: &reqwest::Client,
    port: u16,
    key: &str,
    model: &str,
    limits: Limits,
) -> Result<String, String> {
    let body = serde_json::json!({
        "model": model,
        "stream": true,
        "max_tokens": crate::config::SMOKE_MAX_TOKENS,
        "messages": [{ "role": "user", "content": "Reply with one word." }],
    });
    let sent = http
        .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&body)
        .send();
    let mut response = tokio::time::timeout(limits.first_byte, sent)
        .await
        .map_err(|_| format!("no answer within {:?}", limits.first_byte))?
        .map_err(|e| format!("the request failed: {e}"))?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        return Err(format!("the chat answered {status}"));
    }
    let kind = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if !kind.starts_with("text/event-stream") {
        return Err(format!("the chat did not stream: content type {kind:?}"));
    }
    let mut got = Vec::new();
    loop {
        let chunk = tokio::time::timeout(limits.idle, response.chunk())
            .await
            .map_err(|_| format!("the stream stalled for {:?}", limits.idle))?
            .map_err(|e| format!("the stream broke: {e}"))?;
        let Some(chunk) = chunk else {
            break;
        };
        got.extend_from_slice(&chunk);
        if got.len() as u64 > limits.max_body {
            return Err(format!(
                "the stream is larger than {} bytes",
                limits.max_body
            ));
        }
    }
    check(&got).map(|n| format!("{n} delta(s), then [DONE]"))
}

/// The number of deltas with text in a finished stream.
fn check(body: &[u8]) -> Result<usize, String> {
    let text = std::str::from_utf8(body).map_err(|_| "the stream is not UTF-8".to_string())?;
    let (mut deltas, mut done) = (0, false);
    for data in text.lines().filter_map(|l| l.strip_prefix("data:")) {
        let data = data.trim();
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let event: Value =
            serde_json::from_str(data).map_err(|e| format!("a stream event is not JSON: {e}"))?;
        let choices = event["choices"]
            .as_array()
            .ok_or_else(|| "a stream event has no `choices`".to_string())?;
        let has_text = |c: &Value| {
            ["content", "reasoning_content"]
                .iter()
                .any(|k| c["delta"][k].as_str().is_some_and(|s| !s.is_empty()))
        };
        deltas += usize::from(choices.iter().any(has_text));
    }
    match (done, deltas) {
        (false, _) => Err("the stream ended without [DONE]".into()),
        (true, 0) => Err("the stream has no delta with text".into()),
        (true, n) => Ok(n),
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    fn event(delta: &str) -> String {
        format!("data: {{\"choices\":[{{\"delta\":{delta}}}]}}\n\n")
    }

    /// Verifies: REQ-RT-012/AC1
    #[test]
    fn a_stream_needs_a_text_delta_and_done() {
        let ok = event("{\"reasoning_content\":\"hm\"}") + "data: [DONE]\n\n";
        assert_eq!(check(ok.as_bytes()), Ok(1));
        for bad in [
            event("{\"content\":\"x\"}"),
            event("{\"role\":\"assistant\"}") + "data: [DONE]\n\n",
            "data: {\"choices\":[{\n\ndata: [DONE]\n\n".to_string(),
            "data: {\"error\":{}}\n\ndata: [DONE]\n\n".to_string(),
            "{\"choices\":[]}".to_string(),
        ] {
            assert!(check(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
