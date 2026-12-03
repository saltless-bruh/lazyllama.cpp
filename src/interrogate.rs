//! Moved to crate::model::interrogate; this re-export keeps existing imports working.
pub use crate::model::interrogate::*;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use crate::events::Event;
    use crate::model::interrogate::*;

    /// Verifies: REQ-TUI-007/AC2
    #[test]
    fn timings_in_the_final_chunk_give_measured_pp_and_tg() {
        let m = metrics_from_transcript(
            include_str!("../tests/data/sse/with_timings.txt"),
            Some(530),
            Some(1_000),
        );
        assert_eq!(m.source, Source::Measured);
        assert!((m.pp_tps.unwrap() - 500.0).abs() < 0.01, "{m:?}"); // prompt_n 25 / prompt_ms 50
        assert!((m.tg_tps.unwrap() - 40.0).abs() < 0.01, "{m:?}"); // predicted_n 20 / predicted_ms 500
        assert_eq!(
            render(&m),
            (
                "TTFT: 530ms".to_string(),
                "PP: 500.0 t/s".to_string(),
                "TG: 40.0 t/s".to_string()
            )
        );
    }

    /// Verifies: REQ-TUI-007/AC2, REQ-TUI-006/AC1
    #[test]
    fn no_timings_means_estimated_or_not_available_never_zero() {
        let m = metrics_from_transcript(
            include_str!("../tests/data/sse/without_timings.txt"),
            Some(530),
            Some(1_000),
        );
        assert_eq!(m.source, Source::Estimated);
        assert_eq!(m.pp_tps, None);
        assert_eq!(m.content_chunks, 3);
        assert_eq!(
            render(&m),
            (
                "TTFT: 530ms".to_string(),
                "PP: n/a".to_string(),
                "TG: 3.0 t/s (est.)".to_string()
            )
        );
        let none = metrics_from_transcript("", None, None);
        assert_eq!(
            render(&none),
            (
                "TTFT: n/a".to_string(),
                "PP: n/a".to_string(),
                "TG: n/a".to_string()
            )
        );
    }

    /// Verifies: REQ-TUI-007/AC3
    #[test]
    fn history_lives_under_xdg_state_home() {
        let e = |k: &str| match k {
            "XDG_STATE_HOME" => Some("/st".to_string()),
            "HOME" => Some("/h".to_string()),
            _ => None,
        };
        assert_eq!(
            history_path(&e),
            std::path::PathBuf::from("/st/saltnitor/history")
        );
        let e2 = |k: &str| (k == "HOME").then(|| "/h".to_string());
        assert_eq!(
            history_path(&e2),
            std::path::PathBuf::from("/h/.local/state/saltnitor/history")
        );
    }

    /// Verifies: REQ-TUI-007/AC1
    #[tokio::test]
    async fn strike_posts_to_the_given_port_with_bearer_and_timings_flag() {
        use axum::{Router, extract::State, http::HeaderMap, routing::post};
        use std::sync::{Arc, Mutex};
        type Seen = Arc<Mutex<Option<(String, serde_json::Value)>>>;
        let seen: Seen = Arc::default();
        async fn handler(State(seen): State<Seen>, h: HeaderMap, body: String) -> String {
            let auth = h
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let json = serde_json::from_str(&body).unwrap_or_default();
            *seen.lock().unwrap() = Some((auth, json));
            include_str!("../tests/data/sse/with_timings.txt").to_string()
        }
        let app = Router::new()
            .route("/v1/chat/completions", post(handler))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        strike(
            port,
            Some("client-key".into()),
            r#"{"messages":[]}"#.into(),
            tx,
        )
        .await;
        let mut end = None;
        while let Some(ev) = rx.recv().await {
            if let Event::ApiStreamEnd { metrics, status } = ev {
                end = Some((metrics, status));
            }
        }
        let (metrics, status) = end.unwrap();
        assert_eq!(status, "200 OK");
        assert_eq!(metrics.source, Source::Measured);
        assert!(metrics.ttft_ms.is_some(), "TTFT is measured client-side");
        let (auth, body) = seen.lock().unwrap().clone().unwrap();
        assert_eq!(auth, "Bearer client-key");
        assert_eq!(body["stream"], true);
        assert_eq!(body["timings_per_token"], true);
    }
}
