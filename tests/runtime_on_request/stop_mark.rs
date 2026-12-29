//! The stop mark of a preview or of a confirmation (CR-24): a stop between that and the change
//! wins. Each test places the stop between two direct requests, so no timing is involved.
use super::*;

const MEANWHILE: &str = "stopped in the meantime";

impl World {
    fn token(&self) -> String {
        let file = self.d.runtime_dir().join("lazyllama/admin.token");
        std::fs::read_to_string(file).unwrap().trim().to_string()
    }

    /// `POST path`: the status and the answer.
    pub(super) async fn admin_post(&self, path: &str, body: &Value) -> (u16, Value) {
        let r = reqwest::Client::new()
            .post(self.d.url(path))
            .bearer_auth(self.token())
            .json(body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }

    /// What the TUI reads for its confirmation.
    async fn requests(&self) -> Value {
        reqwest::Client::new()
            .get(self.d.url("/admin/requests"))
            .bearer_auth(self.token())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// The mark that a preview of the change gives; a restart and a hot swap have no preview.
    async fn mark(&self, path: &str, body: &Value) -> String {
        let v = if path.ends_with("restart") || path.ends_with("hotswap") {
            self.requests().await
        } else {
            let mut ask = body.clone();
            ask["dry_run"] = true.into();
            let (code, v) = self.admin_post(path, &ask).await;
            assert_eq!(code, 200, "{path}: {v}");
            v
        };
        v["stop_mark"]
            .as_str()
            .unwrap_or_else(|| panic!("{path}: no mark in {v}"))
            .to_string()
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.d.config_path()).unwrap()
    }
}

fn changes() -> [(&'static str, Value); 6] {
    [
        ("/admin/hotswap", json!({ "model": "S1", "use_key": true })),
        ("/admin/runtime/use", json!({ "runtime": "r2" })),
        ("/admin/profile/apply", json!({ "profile": "S2" })),
        (
            "/admin/profile/S1/params",
            json!({ "params": { "ctx_size": 2048 } }),
        ),
        ("/admin/runtime/validate", json!({ "runtime": "r2" })),
        ("/admin/runtime/restart", json!({})),
    ]
}

fn with_mark(body: &Value, mark: &str) -> Value {
    let mut body = body.clone();
    body["stop_mark"] = mark.into();
    body
}

/// Verifies: REQ-DMN-012/AC1, REQ-RT-010/AC1
///
/// Each route, both kinds of stop, on a runtime that runs and on one that is stopped already.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_between_a_preview_and_the_change_refuses_the_change() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    for already in [false, true] {
        for stop in ["stop", "emergency-stop"] {
            for (path, body) in changes() {
                assert_eq!(w.chat_or_start().await, 200, "{}", w.d.log());
                if already {
                    w.admin_post("/admin/runtime/stop", &Value::Null).await;
                }
                let mark = w.mark(path, &body).await;
                let (code, _) = w
                    .admin_post(&format!("/admin/runtime/{stop}"), &Value::Null)
                    .await;
                assert_eq!(code, 200, "{}", w.d.log());
                let (starts, config) = (w.starts(), w.config_text());
                let (code, v) = w.admin_post(path, &with_mark(&body, &mark)).await;
                let case = format!("{path} {stop} already={already}: {v}");
                assert_eq!(code, 409, "{case}");
                assert_eq!(v["error"]["code"], "PROCESS_CHANGED", "{case}");
                assert!(v.to_string().contains(MEANWHILE), "{case}");
                assert_eq!(w.starts(), starts, "{case}");
                assert_eq!(
                    w.config_text(),
                    config,
                    "a refused change writes nothing: {case}"
                );
                assert_eq!(w.status().await["runtime"]["health"], "stopped", "{case}");
            }
        }
    }
    // the mark of the screen that shows the stop is good, and so is no mark at all
    let held = w.requests().await;
    assert_eq!(held["stopped"], true, "{held}");
    let mark = held["stop_mark"].as_str().unwrap();
    let body = json!({ "profile": "S2", "stop_mark": mark });
    let (code, v) = w.admin_post("/admin/profile/apply", &body).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    let held = w.requests().await;
    assert_eq!(held["stopped"], false, "{held}");
    assert_eq!(held["stop_mark"], mark, "a change is no stop: {held}");
    w.admin_post("/admin/runtime/stop", &Value::Null).await;
    let (code, v) = w
        .admin_post("/admin/profile/apply", &json!({ "profile": "S2" }))
        .await;
    assert_eq!(code, 200, "without a mark as before: {v}");
}

/// Verifies: REQ-DMN-012/AC1, REQ-RT-010/AC1
///
/// The mark names the daemon run: a restarted daemon gives no equal one.
#[tokio::test(flavor = "multi_thread")]
async fn a_mark_of_another_daemon_run_is_refused() {
    let first = world("", &two_served()).await;
    let old = first.requests().await["stop_mark"]
        .as_str()
        .unwrap()
        .to_string();
    drop(first);
    let w = world("", &two_served()).await;
    w.waiting().await;
    let body = json!({ "profile": "S2", "stop_mark": old });
    let (code, v) = w.admin_post("/admin/profile/apply", &body).await;
    assert_eq!(code, 409, "{v}");
    assert_eq!(w.starts(), 0, "{}", w.d.log());
}

/// Verifies: REQ-DMN-012/AC1, REQ-RT-010/AC1
///
/// A stop while the change itself is under way wins too.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_a_marked_change_wins() {
    let w = std::sync::Arc::new(world_of("", &two_served(), MODELS, Build::SlowTarget).await);
    w.waiting().await;
    let mark = w.requests().await["stop_mark"]
        .as_str()
        .unwrap()
        .to_string();
    let run = w.clone();
    let change = tokio::spawn(async move {
        let body = json!({ "runtime": "r2", "stop_mark": mark });
        run.admin_post("/admin/runtime/use", &body).await
    });
    w.probing().await;
    w.admin_post("/admin/runtime/stop", &Value::Null).await;
    let (code, v) = change.await.unwrap();
    assert_ne!(code, 200, "{v}");
    assert_eq!(w.starts(), 0, "{v}\n{}", w.d.log());
}

/// Verifies: REQ-DMN-012/AC1, REQ-TUI-013/AC1
///
/// The TUI sends the mark of its prompt with a tuner apply and with a hot swap.
#[tokio::test(flavor = "multi_thread")]
async fn the_tui_sends_the_mark_of_its_prompt_with_each_change() {
    let w = world("", &two_served()).await;
    w.waiting().await;
    assert_eq!(w.chat("S1").await.0, 200, "{}", w.d.log());
    let mut tui = Screen::of(&w).await;
    let actions = || {
        [
            Action::ApplyTuner {
                profile: "S1".into(),
                params: [("ctx_size".to_string(), Some(json!(2048)))].into(),
                resident: Some(true),
                restart: true,
            },
            Action::HotSwap("S1".into()),
        ]
    };
    for (first, action) in actions().into_iter().zip(actions()) {
        let held = lazyllama::tui::disruption::hold(&mut tui.app, first);
        dispatch(held, &mut tui.app, &tui.ctx);
        tui.settle().await;
        w.admin_post("/admin/runtime/stop", &Value::Null).await;
        // only what this change says counts
        tui.app.panels.tuner.messages.clear();
        let (config, logs) = (w.config_text(), tui.app.logs.len());
        dispatch(action, &mut tui.app, &tui.ctx);
        tui.settle().await;
        assert_eq!(w.config_text(), config);
        let said = format!(
            "{:?} {:?}",
            tui.app.logs.range(logs..),
            tui.app.panels.tuner
        );
        assert!(said.contains(MEANWHILE), "{said}");
    }
}
