// tests may unwrap: a panic is the failure signal (REQ-CI-007 scopes the deny to non-test code)
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use fake_llama_server::{Fault, Scenario};
use serde_json::json;
use tokio::sync::mpsc;

use super::body_budget::BodyBudget;
use super::*;
use crate::events::Event;

fn meta(model: &str, offload: bool, v: Option<f64>, r: Option<f64>) -> ProfileMeta {
    ProfileMeta {
        model: model.into(),
        offload,
        est_vram_gb: v,
        est_ram_gb: r,
        serve: true,
        server: None,
        files_authoritative: false,
        runtime: None,
        profile: None,
    }
}

use serde_json::Value;

const SCENARIOS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/scenarios");

fn scenario(name: &str) -> Scenario {
    Scenario::from_file(std::path::Path::new(&format!("{SCENARIOS}/{name}")))
        .expect("scenario fixture")
}
/// Zero estimates + zero reserves: the oracle passes on any host, GPU or not (design D1).
fn fits() -> ProfileMeta {
    meta("m-7b-Q4_K_M.gguf", false, Some(0.0), Some(0.0))
}
/// An estimate no machine has: the oracle rejects on any host (design D1).
fn never_fits() -> ProfileMeta {
    meta("m-7b-Q4_K_M.gguf", false, Some(1.0e6), Some(0.0))
}

struct Rig {
    base: String,
    fake: fake_llama_server::Handle,
    events: mpsc::Receiver<Event>,
    http: reqwest::Client,
}

impl Rig {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
    fn endpoint(&self) -> String {
        format!("{}/v1", self.fake.base_url())
    }
    fn upstream_chats(&self) -> Vec<Value> {
        self.fake
            .recorder
            .of_kind("request")
            .into_iter()
            .filter(|r| r["path"] == "/v1/chat/completions")
            .collect()
    }
    async fn post_json(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .http
            .post(self.url(path))
            .json(&body)
            .send()
            .await
            .unwrap();
        let s = r.status().as_u16();
        (s, r.json().await.unwrap_or(Value::Null))
    }
    async fn post_raw(&self, path: &str, body: &'static str) -> (u16, String, String) {
        let r = self
            .http
            .post(self.url(path))
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        let s = r.status().as_u16();
        let ct = r
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        (s, ct, r.text().await.unwrap())
    }
}

/// Real ControlApi + real `serve()` route table on a free loopback port, in front of the fake.
async fn rig(scenario: Scenario, profiles: &[(&str, ProfileMeta)], token: Option<&str>) -> Rig {
    rig_budget(scenario, profiles, token, None).await
}

async fn rig_budget(
    scenario: Scenario,
    profiles: &[(&str, ProfileMeta)],
    token: Option<&str>,
    budget: Option<Duration>,
) -> Rig {
    rig_adjusted(scenario, profiles, token, |api| {
        api.load_budget(budget.unwrap_or(Duration::from_millis(crate::config::MODEL_LOAD_MS)))
    })
    .await
}

/// `rig` over an API that `adjust` changes before it is served.
async fn rig_adjusted(
    scenario: Scenario,
    profiles: &[(&str, ProfileMeta)],
    token: Option<&str>,
    adjust: impl FnOnce(ControlApi) -> ControlApi,
) -> Rig {
    let fake = fake_llama_server::spawn(scenario).await;
    let (tx, events) = mpsc::channel(256);
    let profiles = profiles
        .iter()
        .map(|(k, p)| (k.to_string(), p.clone()))
        .collect();
    let api = ControlApi::new(
        profiles,
        fake.base_url(),
        None,
        token.map(str::to_string),
        0.0,
        0.0,
        tx,
    )
    .unwrap();
    let api = Arc::new(adjust(api));
    let http = reqwest::Client::new();
    for _ in 0..20 {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let task = tokio::spawn(serve(api.clone(), addr));
        let base = format!("http://{addr}");
        for _ in 0..50 {
            if let Ok(r) = http.get(format!("{base}/healthz")).send().await
                && r.status() == 200
            {
                return Rig {
                    base,
                    fake,
                    events,
                    http,
                };
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        task.abort(); // port was taken between bind and serve; try another
    }
    panic!("control API did not come up");
}

fn stages(sse: &str) -> Vec<Value> {
    sse.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .map(|d| serde_json::from_str(d).unwrap())
        .collect()
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-TST-002/AC1
#[tokio::test]
async fn healthz_is_200() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    assert_eq!(
        r.http.get(r.url("/healthz")).send().await.unwrap().status(),
        200
    );
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-TST-002/AC1, REQ-PRX-014/AC1, REQ-PRX-014/AC2
#[tokio::test]
async fn bd28_models_lists_only_available_profiles() {
    // Known defect BD-28 (baseline/DEFECTS.md), fixed by T4.9: the list was every configured
    // profile; it is now the served profiles whose model file exists. This is the deliberate
    // change of the pin (REQ-MIG-002/AC3).
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("a.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let mut on_disk = fits();
    on_disk.model = model.display().to_string();
    on_disk.files_authoritative = true;
    let mut gone = fits();
    gone.model = dir.path().join("b.gguf").display().to_string();
    gone.files_authoritative = true;
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", on_disk), ("B", gone)],
        None,
    )
    .await;
    let v: Value = r
        .http
        .get(r.url("/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["object"], "list");
    let mut ids: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, ["A"]);
    assert!(
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["object"] == "model" && m["owned_by"] == "lazyllama")
    );
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
#[tokio::test]
async fn status_reports_resident_models_and_numeric_telemetry() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits()), ("B", fits())],
        None,
    )
    .await;
    let v: Value = r
        .http
        .get(r.url("/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["resident_models"], json!(["A"]));
    assert_eq!(v["endpoint"], json!(r.endpoint()));
    let mut profiles: Vec<&str> = v["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    profiles.sort();
    assert_eq!(profiles, ["A", "B"]);
    for k in ["vram_used_gb", "vram_total_gb", "ram_free_gb"] {
        assert!(v[k].is_f64(), "{k} = {}", v[k]);
    }
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-MIG-007/AC2
#[tokio::test]
async fn ensure_already_resident_skips_the_warm_load() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "A"})).await;
    assert_eq!(
        (s, v),
        (
            200,
            json!({"status": "already_resident", "model": "A", "endpoint": r.endpoint()})
        )
    );
    assert!(r.upstream_chats().is_empty());
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-MIG-007/AC2
#[tokio::test]
async fn ensure_loads_with_a_one_token_warm_request() {
    let mut r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits()), ("B", fits())],
        None,
    )
    .await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "B"})).await;
    assert_eq!(s, 200);
    assert_eq!(
        (v["status"].as_str(), v["model"].as_str()),
        (Some("loaded"), Some("B"))
    );
    assert_eq!(v["endpoint"], json!(r.endpoint()));
    assert!(v["load_ms"].is_u64());
    assert_eq!(v["vram_estimate_gb"], json!(0.0));
    assert!(v.get("detail").is_none());
    let chats = r.upstream_chats();
    assert_eq!(chats.len(), 1);
    let warm: Value = serde_json::from_str(chats[0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(
        warm,
        json!({"model": "B", "messages": [{"role": "user", "content": "warmup"}], "max_tokens": 1})
    );
    assert_eq!(r.fake.loaded(), vec!["B"]);
    let mut active = vec![];
    while let Ok(e) = r.events.try_recv() {
        if let Event::ActiveModelSet(m) = e {
            active.push(m);
        }
    }
    assert_eq!(active, ["B"]);
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
#[tokio::test]
async fn ensure_unknown_profile_is_404_envelope() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "Z"})).await;
    assert_eq!(s, 404);
    assert_eq!(v["error"]["code"], "MODEL_NOT_FOUND");
    assert_eq!(
        v["error"]["message"],
        "unknown model 'Z': unknown profile 'Z'"
    );
    assert!(
        v["error"]["request_id"].is_string(),
        "the envelope body carries the request id (REQ-PRX-009/AC2)"
    );
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-007/AC2, REQ-ERR-001/AC1
#[tokio::test]
async fn ensure_oracle_reject_is_507_envelope() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("B", never_fits())],
        None,
    )
    .await;
    let http = r
        .http
        .post(r.url("/v1/ensure"))
        .json(&json!({"profile": "B"}));
    let resp = http.send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 507);
    assert_eq!(resp.headers()["content-type"], "application/json");
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "ORACLE_REJECTED");
    assert_eq!(v["error"]["type"], "server_error");
    assert_eq!(v["error"]["details"]["need_vram_gb"], json!(1.0e6));
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("need ~1000000.0GB VRAM (have "),
        "{v}"
    );
    assert!(r.upstream_chats().is_empty());
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
#[tokio::test]
async fn ensure_force_bypasses_the_oracle() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("B", never_fits())],
        None,
    )
    .await;
    let (s, v) = r
        .post_json("/v1/ensure", json!({"profile": "B", "force": true}))
        .await;
    assert_eq!((s, v["status"].as_str()), (200, Some("loaded")));
    assert_eq!(v["vram_estimate_gb"], json!(1.0e6));
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-TST-002/AC1
#[tokio::test]
async fn ensure_reports_router_failure_as_502_envelope() {
    let sc = scenario("control-api-legacy.toml").with_fault(
        "POST /v1/chat/completions",
        Fault::Status {
            code: 500,
            body: "boom".into(),
        },
    );
    let r = rig(sc, &[("B", fits())], None).await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "B"})).await;
    assert_eq!(s, 502);
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED");
    assert_eq!(
        v["error"]["message"],
        "load failed: router load failed: router returned 500 Internal Server Error"
    );
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-TST-002/AC1
#[tokio::test]
async fn ensure_requires_the_bearer_when_a_token_is_set() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits())],
        Some("t0k"),
    )
    .await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "A"})).await;
    assert_eq!(s, 401);
    assert_eq!(v["error"]["code"], "AUTH_REQUIRED");
    assert_eq!(v["error"]["type"], "authentication_error");
    let ok = r
        .http
        .post(r.url("/v1/ensure"))
        .bearer_auth("t0k")
        .json(&json!({"profile": "A"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
#[tokio::test]
async fn ensure_stream_emits_stages_in_order() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits()), ("B", fits())],
        None,
    )
    .await;
    let text = r
        .http
        .get(r.url("/v1/ensure/stream?profile=B"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let st = stages(&text);
    let names: Vec<&str> = st.iter().map(|s| s["stage"].as_str().unwrap()).collect();
    assert_eq!(names, ["received", "oracle_ok", "loading", "done"]);
    assert_eq!(
        st[0],
        json!({"stage": "received", "profile": "B", "model": "B"})
    );
    assert_eq!(st[3]["status"], "loaded");
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2
#[tokio::test]
async fn ensure_stream_rejects_a_wrong_query_token() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits())],
        Some("t0k"),
    )
    .await;
    let bad = r
        .http
        .get(r.url("/v1/ensure/stream?profile=A&token=nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);
    assert_eq!(bad.headers()["content-type"], "application/json");
    let v: Value = bad.json().await.unwrap();
    assert_eq!(v["error"]["code"], "AUTH_REQUIRED");
}

/// BD-04 fixed by T1.9: a correct `?token=` is refused unless `allow_query_token` is set (REQ-SEC-005/AC2).
///
/// Verifies: REQ-SEC-005/AC2
#[tokio::test]
async fn query_token_is_refused_by_default_bd04_fixed() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits())],
        Some("t0k"),
    )
    .await;
    let refused = r
        .http
        .get(r.url("/v1/ensure/stream?profile=A&token=t0k"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 401);
    let v: Value = refused.json().await.unwrap();
    assert_eq!(v["error"]["code"], "AUTH_REQUIRED");
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-MIG-007/AC1, REQ-TST-002/AC1
#[tokio::test]
async fn chat_forwards_the_body_unchanged_after_ensure() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    const BODY: &str = r#"{"model":"A","messages":[{"role":"user","content":"hi"}]}"#;
    let (s, _, text) = r.post_raw("/v1/chat/completions", BODY).await;
    assert_eq!(s, 200);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["choices"][0]["message"]["content"], "Hello from fake");
    let chats = r.upstream_chats();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["body"], BODY);
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-MIG-007/AC1
#[tokio::test]
async fn chat_hot_swaps_a_non_resident_model_first() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("A", fits()), ("B", fits())],
        None,
    )
    .await;
    const BODY: &str = r#"{"model":"B","messages":[{"role":"user","content":"hi"}]}"#;
    assert_eq!(r.post_raw("/v1/chat/completions", BODY).await.0, 200);
    let chats = r.upstream_chats();
    assert_eq!(chats.len(), 2);
    let warm: Value = serde_json::from_str(chats[0]["body"].as_str().unwrap()).unwrap();
    assert_eq!(warm["max_tokens"], 1);
    assert_eq!(chats[1]["body"], BODY);
    assert_eq!(r.fake.loaded(), vec!["B"]);
}

/// Verifies: REQ-ERR-001/AC1, REQ-MIG-002/AC1
#[tokio::test]
async fn chat_errors_are_json_envelopes() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    let (s, ct, text) = r
        .post_raw("/v1/chat/completions", r#"{"messages":[]}"#)
        .await;
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((s, ct.as_str()), (400, "application/json"));
    assert_eq!(v["error"]["code"], "REQUEST_INVALID");
    assert_eq!(v["error"]["message"], "missing 'model' in request body");
    let (s, ct, text) = r
        .post_raw("/v1/chat/completions", r#"{"model":"Z","messages":[]}"#)
        .await;
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((s, ct.as_str()), (404, "application/json"));
    assert_eq!(v["error"]["code"], "MODEL_NOT_FOUND");
    assert_eq!(
        v["error"]["message"],
        "unknown model 'Z': unknown profile 'Z'"
    );
}

/// Verifies: REQ-MIG-002/AC1, REQ-MIG-002/AC2, REQ-TST-002/AC1
#[tokio::test]
async fn chat_passes_upstream_5xx_through() {
    let sc = scenario("control-api-legacy.toml").with_fault(
        "POST /v1/chat/completions",
        Fault::Status {
            code: 503,
            body: r#"{"error":"busy"}"#.into(),
        },
    );
    let r = rig(sc, &[("A", fits())], None).await;
    let (s, ct, text) = r
        .post_raw("/v1/chat/completions", r#"{"model":"A","messages":[]}"#)
        .await;
    assert_eq!(
        (s, ct.as_str(), text.as_str()),
        (503, "application/json", r#"{"error":"busy"}"#)
    );
}

/// Verifies: REQ-ERR-001/AC1, REQ-MIG-002/AC1
#[tokio::test]
async fn chat_oracle_reject_is_507_envelope() {
    let r = rig(
        scenario("control-api-legacy.toml"),
        &[("B", never_fits())],
        None,
    )
    .await;
    let (s, _, text) = r
        .post_raw("/v1/chat/completions", r#"{"model":"B","messages":[]}"#)
        .await;
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(s, 507);
    assert_eq!(v["error"]["code"], "ORACLE_REJECTED");
    assert_eq!(v["error"]["details"]["need_vram_gb"], json!(1.0e6));
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("'B' needs ~1000000.0GB VRAM"),
        "{v}"
    );
}

/// BD-02 fixed by T1.11: the first byte through LazyLlama arrives long before the stream ends
/// (the baseline buffered the whole body). Verifies: REQ-MIG-007/AC1, REQ-PRX-002/AC1
#[tokio::test]
async fn first_byte_arrives_before_completion_bd02_fixed() {
    async fn first_byte(http: &reqwest::Client, url: String) -> (u16, u128, u128) {
        let t0 = std::time::Instant::now();
        let mut resp = http
            .post(url)
            .header("Content-Type", "application/json")
            .body(r#"{"model":"A","stream":true,"messages":[]}"#)
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let mut first = None;
        while let Some(_c) = resp.chunk().await.unwrap() {
            first.get_or_insert(t0.elapsed().as_millis());
        }
        (status, first.unwrap_or(0), t0.elapsed().as_millis())
    }
    let r = rig(scenario("bd02-slow-stream.toml"), &[("A", fits())], None).await;
    let direct = first_byte(
        &r.http,
        format!("{}/v1/chat/completions", r.fake.base_url()),
    )
    .await;
    let via = first_byte(&r.http, r.url("/v1/chat/completions")).await;
    println!(
        "BD-02 direct: status={} first_byte_ms={} total_ms={}",
        direct.0, direct.1, direct.2
    );
    println!(
        "BD-02 via lazyllama: status={} first_byte_ms={} total_ms={}",
        via.0, via.1, via.2
    );
    assert_eq!((direct.0, via.0), (200, 200));
    // Five 200 ms-spaced pieces plus [DONE]: a buffering proxy would deliver its first byte at
    // the very end (first == total). Streaming delivers it in the first sixth of the stream.
    assert!(
        via.1 * 3 < via.2,
        "first byte at {} ms of {} ms total: the proxy is buffering",
        via.1,
        via.2
    );
}

/// BD-32: a router that reports `"status": {"value": "loaded"}` (the captured format) has its
/// resident model recognized, so the already-resident fast path can fire.
///
/// Verifies: REQ-RT-022/AC2
#[tokio::test]
async fn status_object_router_reports_resident_models() {
    let sc = Scenario::default().with_model("A", true); // default = status objects
    let r = rig(sc, &[("A", fits())], None).await;
    let v: Value = r
        .http
        .get(r.url("/v1/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["resident_models"], json!(["A"]));
    // and the fast path: ensuring the resident model loads nothing
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "A"})).await;
    assert_eq!(s, 200);
    assert_eq!(v["status"], "already_resident");
    assert!(r.upstream_chats().is_empty(), "no warm request was sent");
}

/// A router started with `--no-models-autoload` refuses the warm request for a model that is
/// not loaded; ensure then loads it through `POST /models/load` and waits until it is READY.
///
/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn ensure_loads_through_the_router_when_autoload_is_off() {
    let mut sc = Scenario::default()
        .with_model("A", true)
        .with_model("B", false);
    sc.no_autoload = true;
    let r = rig(sc, &[("A", fits()), ("B", fits())], None).await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "B"})).await;
    assert_eq!((s, v["status"].as_str()), (200, Some("loaded")), "{v}");
    assert!(r.fake.loaded().contains(&"B".to_string()));
    assert_eq!(r.fake.recorder.of_kind("autoload_refused").len(), 1);
}

/// The refusal of the warm request has no pinned status: a 4xx (tested above) or a 503 sends
/// `ensure` to the router's load endpoint; another 5xx stays a failed load (tests below).
///
/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn ensure_loads_through_the_router_after_a_503_refusal_of_the_warm_request() {
    let sc = Scenario::default().with_model("B", false).with_fault(
        "POST /v1/chat/completions",
        Fault::Status {
            code: 503,
            body: "{}".into(),
        },
    );
    let r = rig(sc, &[("B", fits())], None).await;
    let (s, v) = r.post_json("/v1/ensure", json!({"profile": "B"})).await;
    assert_eq!((s, v["status"].as_str()), (200, Some("loaded")), "{v}");
    assert_eq!(r.fake.loaded(), vec!["B"]);
}

/// A load the router accepts and never finishes ends with the typed load error at the budget.
///
/// Verifies: REQ-RT-022/AC1
#[tokio::test]
async fn a_load_that_never_reaches_loaded_is_the_typed_error_at_the_budget() {
    let mut sc = Scenario {
        no_autoload: true,
        ..Scenario::default()
    };
    sc.models.push(fake_llama_server::ModelSpec {
        id: "B".into(),
        loaded: false,
        never_loads: true,
    });
    let r = rig_budget(sc, &[("B", fits())], None, Some(Duration::from_millis(600))).await;
    let t = std::time::Instant::now();
    let (s, ct, text) = tokio::time::timeout(
        Duration::from_secs(10),
        r.post_raw("/v1/chat/completions", r#"{"model":"B","messages":[]}"#),
    )
    .await
    .expect("the load ended at the budget, not never");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{ct}: {text}"));
    assert_eq!(s, 502, "{text}");
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED", "{text}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not loaded in time"),
        "{text}"
    );
}

/// Verifies: REQ-ERR-001/AC1, REQ-MIG-002/AC1, REQ-TST-002/AC1
#[tokio::test]
async fn chat_load_failure_is_502_envelope() {
    let sc = scenario("control-api-legacy.toml").with_fault(
        "POST /v1/chat/completions",
        Fault::Status {
            code: 500,
            body: "boom".into(),
        },
    );
    let r = rig(sc, &[("A", fits()), ("B", fits())], None).await;
    let (s, ct, text) = r
        .post_raw("/v1/chat/completions", r#"{"model":"B","messages":[]}"#)
        .await;
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((s, ct.as_str()), (502, "application/json"));
    assert_eq!(v["error"]["code"], "RUNTIME_START_FAILED");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("router returned 500"),
        "{v}"
    );
}

/// The upstream drops the connection after its headers were sent. Streaming means the status is
/// already committed, so there is no 502 envelope any more (the baseline buffered the body and
/// could still send one): the downstream body ends in an error with nothing fabricated.
/// A reset *before* headers still yields 502 `RUNTIME_UNHEALTHY` (REQ-PRX-008/AC2, T1.12).
/// Verifies: REQ-PRX-011/AC1, REQ-MIG-002/AC1
#[tokio::test]
async fn chat_upstream_crash_after_headers_aborts_the_body_without_fabrication() {
    let sc = scenario("control-api-legacy.toml")
        .with_fault("POST /v1/chat/completions", Fault::CrashAfter { chunks: 0 });
    let r = rig(sc, &[("A", fits())], None).await;
    let resp = r
        .http
        .post(r.url("/v1/chat/completions"))
        .header("Content-Type", "application/json")
        .body(r#"{"model":"A","messages":[]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "headers were already committed upstream"
    );
    assert!(
        resp.bytes().await.is_err(),
        "the body must end in an error, not in a clean (fabricated) end"
    );
}

/// Verifies: REQ-PRX-020/AC1
#[tokio::test]
async fn unknown_v1_path_is_404_endpoint_not_supported() {
    let r = rig(scenario("control-api-legacy.toml"), &[("A", fits())], None).await;
    let resp = r.http.get(r.url("/v1/embeddings")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    assert_eq!(resp.headers()["content-type"], "application/json");
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "ENDPOINT_NOT_SUPPORTED");
    let resp = r.http.post(r.url("/nope")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    assert_eq!(resp.headers()["content-type"], "application/json");
    let v: Value = resp.json().await.unwrap();
    assert_eq!(v["error"]["code"], "ENDPOINT_NOT_SUPPORTED");
}

// ── the budget of request bodies (CR-20) ────────────────────────────────────────────────

/// A chat body of exactly `len` bytes.
fn chat_body(len: usize) -> String {
    let frame = r#"{"model":"A","pad":""}"#.len();
    format!(r#"{{"model":"A","pad":"{}"}}"#, "x".repeat(len - frame))
}

/// A rig whose daemon holds at most `room` bytes of request bodies.
async fn capped(scenario: Scenario, room: u64) -> (Rig, Arc<BodyBudget>) {
    let budget = BodyBudget::new(room);
    let used = budget.clone();
    let rig = rig_adjusted(scenario, &[("A", fits())], None, |mut api| {
        api.bodies = budget;
        api
    })
    .await;
    (rig, used)
}

async fn chat(http: reqwest::Client, url: String, body: String) -> reqwest::Response {
    http.post(url).body(body).send().await.unwrap()
}

/// Until `done`; the guard only ends a test that would hang.
async fn until(mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("never happened");
}

fn hangs_before_headers() -> Scenario {
    let mut s = scenario("bd02-slow-stream.toml");
    s.routes
        .insert("POST /v1/chat/completions".into(), Fault::HangBeforeHeaders);
    s
}

#[test]
fn the_daemons_budget_is_the_fixed_limit() {
    let (tx, _rx) = mpsc::channel(1);
    let api = ControlApi::new(Default::default(), String::new(), None, None, 0.0, 0.0, tx);
    assert_eq!(
        api.unwrap().bodies.limit(),
        crate::config::MAX_BUFFERED_BYTES
    );
}

#[tokio::test]
async fn a_body_above_the_room_left_is_503_until_the_held_one_is_gone() {
    let (rig, used) = capped(hangs_before_headers(), 150).await;
    let url = rig.url("/v1/chat/completions");
    let held = tokio::spawn(chat(rig.http.clone(), url.clone(), chat_body(100)));
    until(|| !rig.upstream_chats().is_empty()).await;
    assert_eq!(used.used(), 100);

    let refused = chat(rig.http.clone(), url, chat_body(100)).await;
    assert_eq!(refused.status(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    let answer: Value = refused.json().await.unwrap();
    assert_eq!(answer["error"]["code"], "MODEL_BUSY", "{answer}");
    for route in ["/v1/embeddings", "/v1/rerank"] {
        let helper = chat(rig.http.clone(), rig.url(route), chat_body(100)).await;
        assert_eq!(helper.status(), 503, "{route}");
        let answer: Value = helper.json().await.unwrap();
        assert_eq!(answer["error"]["code"], "MODEL_BUSY", "{route}: {answer}");
    }
    assert_eq!(used.used(), 100);
    assert_eq!(rig.upstream_chats().len(), 1);

    // the client leaves: the handler is dropped, and its body with it
    held.abort();
    until(|| used.used() == 0).await;
}

#[tokio::test]
async fn a_body_is_given_back_once_it_has_gone_upstream() {
    let (rig, used) = capped(scenario("bd02-slow-stream.toml"), 150).await;
    let url = rig.url("/v1/chat/completions");
    let mut stream = chat(rig.http.clone(), url.clone(), chat_body(100)).await;
    assert!(stream.chunk().await.unwrap().is_some());
    // the answer still streams, and the body no longer counts
    until(|| used.used() == 0).await;
    let second = chat(rig.http.clone(), url, chat_body(100)).await;
    assert_eq!(second.status(), 200);
}

/// The refused client is still sending: the answer must reach it all the same. It sends in
/// pieces with pauses, so a server that answers and closes early breaks its pipe.
#[tokio::test]
async fn a_client_refused_for_want_of_room_gets_the_answer() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const PIECE: usize = 100 * 1024;
    let (rig, used) = capped(scenario("bd02-slow-stream.toml"), 1024).await;
    let mut client = tokio::net::TcpStream::connect(rig.base.trim_start_matches("http://"))
        .await
        .unwrap();
    let head = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Content-Length: {}\r\n\r\n",
        30 * PIECE
    );
    client.write_all(head.as_bytes()).await.unwrap();
    for n in 0..30 {
        let sent = client.write_all(&[b' '; PIECE]).await;
        assert!(sent.is_ok(), "piece {n}: {sent:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut got = String::new();
    client.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 503 "), "{got}");
    assert!(got.contains("MODEL_BUSY"), "{got}");
    assert_eq!(used.used(), 0);
}

/// A declared length takes no room; what has arrived does, until the client is gone.
#[tokio::test]
async fn an_upload_that_is_broken_off_gives_its_bytes_back() {
    use tokio::io::AsyncWriteExt;
    let (rig, used) = capped(scenario("bd02-slow-stream.toml"), 1 << 20).await;
    let mut client = tokio::net::TcpStream::connect(rig.base.trim_start_matches("http://"))
        .await
        .unwrap();
    let head = "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000\r\n\r\n";
    client.write_all(head.as_bytes()).await.unwrap();
    client.write_all(&[b' '; 10]).await.unwrap();
    until(|| used.used() == 10).await;
    drop(client);
    until(|| used.used() == 0).await;
}

// ── a client that does not read (CR-20) ─────────────────────────────────────────────────

/// An answer far larger than the socket buffers between the daemon and a client.
fn huge_answer() -> Scenario {
    let mut s = scenario("bd02-slow-stream.toml");
    s.routes.insert(
        "POST /v1/chat/completions".into(),
        Fault::RawChunks {
            items: vec!["x".repeat(64 * 1024); 512],
            delay_ms: 0,
            code: 200,
            content_type: "text/event-stream".into(),
            headers: Vec::new(),
        },
    );
    s
}

#[test]
fn the_daemons_stall_time_is_the_fixed_limit() {
    let (tx, _rx) = mpsc::channel(1);
    let api = ControlApi::new(Default::default(), String::new(), None, None, 0.0, 0.0, tx);
    let fixed = Duration::from_millis(crate::config::CLIENT_STALL_MS);
    assert_eq!(api.unwrap().client_stall, fixed);
}

/// The daemon's server and app over the fake runtime, with a client that asks for the huge
/// answer and reads nothing of it. The cap of the server is 1.
struct Silent {
    client: tokio::net::TcpStream,
    addr: std::net::SocketAddr,
    flight: Arc<InFlight>,
    events: mpsc::Receiver<Event>,
    _stop: tokio::sync::watch::Sender<bool>,
    _fake: fake_llama_server::Handle,
}

/// `relay_stall` is the time of the pump, `write_stall` the one of the socket.
async fn silent_client(relay_stall: Duration, write_stall: Duration) -> Silent {
    silent_client_of("HTTP/1.1", relay_stall, write_stall).await
}

async fn silent_client_of(version: &str, relay_stall: Duration, write_stall: Duration) -> Silent {
    use tokio::io::AsyncWriteExt;
    let fake = fake_llama_server::spawn(huge_answer()).await;
    let (tx, events) = mpsc::channel(256);
    let profiles = [("A".to_string(), fits())].into_iter().collect();
    let flight = InFlight::new();
    let mut api = ControlApi::new(profiles, fake.base_url(), None, None, 0.0, 0.0, tx)
        .unwrap()
        .gate(Arc::default(), flight.clone());
    api.client_stall = relay_stall;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = app(Arc::new(api)).unwrap();
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let limits = crate::daemon::tcp_server::Limits {
        max_connections: 1,
        head_time: Duration::from_secs(60),
        idle_time: Duration::from_secs(60),
        stall_time: write_stall,
    };
    tokio::spawn(crate::daemon::tcp_server::serve(
        listener, app, limits, stopping,
    ));

    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body = r#"{"model":"A"}"#;
    let request = format!(
        "POST /v1/chat/completions {version}\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    client.write_all(request.as_bytes()).await.unwrap();
    until(|| flight.active() == 1).await;
    Silent {
        client,
        addr,
        flight,
        events,
        _stop: stop,
        _fake: fake,
    }
}

impl Silent {
    /// The slot comes back and the connection goes, while the client has not read a byte.
    async fn is_cut_off(&self) {
        tokio::time::timeout(Duration::from_secs(20), self.flight.wait_idle())
            .await
            .expect("the slot is still held");
        let second = reqwest::get(format!("http://{}/healthz", self.addr));
        let second = tokio::time::timeout(Duration::from_secs(20), second).await;
        let second = second.expect("the connection is still held").unwrap();
        assert_eq!(second.status(), 200);
    }

    /// What the client finds when it reads at last is not a complete answer.
    async fn finds_no_complete_answer(&mut self) {
        use tokio::io::AsyncReadExt;
        let mut got = Vec::new();
        // a reset is a close as well
        let _ = tokio::time::timeout(Duration::from_secs(30), self.client.read_to_end(&mut got))
            .await
            .expect("the connection stays open");
        assert!(!got.ends_with(b"0\r\n\r\n"), "the answer looks complete");
    }

    /// Every abort that was logged until now.
    fn aborts(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            if let Event::LogLine(line) = event
                && line.starts_with("UPSTREAM_STREAM_ABORTED request_id=")
            {
                lines.push(line);
            }
        }
        lines
    }
}

/// A change that does not force waits for the slot and goes on once the silent client is given
/// up. Whichever timer is first, the stall is logged once.
#[tokio::test]
async fn a_client_that_stops_reading_loses_its_slot_and_its_connection() {
    let (short, long) = (Duration::from_millis(500), Duration::from_secs(60));
    for (relay, write) in [(short, long), (long, short), (short, short)] {
        let mut silent = silent_client(relay, write).await;
        silent.is_cut_off().await;
        silent.finds_no_complete_answer().await;
        let aborts = silent.aborts();
        assert_eq!(aborts.len(), 1, "{relay:?} {write:?}: {aborts:?}");
        assert!(aborts[0].ends_with(" client stopped reading"), "{aborts:?}");
    }
}

/// An answer of HTTP/1.0 ends where the connection ends, so a cut one must not end in an
/// orderly way, also when the timer of the relay is the one that cuts it.
#[tokio::test]
async fn an_answer_that_only_the_close_ends_is_reset_when_the_relay_gives_up() {
    use tokio::io::AsyncReadExt;
    let (short, long) = (Duration::from_millis(500), Duration::from_secs(60));
    let mut silent = silent_client_of("HTTP/1.0", short, long).await;
    silent.is_cut_off().await;
    let mut got = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(30), silent.client.read_to_end(&mut got));
    let read = read.await.expect("the connection stays open");
    assert!(read.is_err(), "a normal end after {} bytes", got.len());
}

/// A forced switch ends the relay of a client that reads nothing, and the relay's timer with
/// it. The connection is left to the timer of the socket.
#[tokio::test]
async fn a_stream_that_a_forced_switch_ended_does_not_keep_its_connection() {
    let mut silent = silent_client(Duration::from_secs(60), Duration::from_secs(5)).await;
    // until the socket takes no more; nothing tells from outside when that is
    tokio::time::sleep(Duration::from_millis(500)).await;
    let cancelled = tokio::time::Instant::now();
    assert_eq!(silent.flight.cancel_all(), 1);
    silent.is_cut_off().await;
    // the body's error closes a connection in milliseconds while the socket still takes data:
    // only the timer of the socket, which was already running, needs this long
    let took = cancelled.elapsed();
    assert!(
        took >= Duration::from_secs(2),
        "closed after {took:?}: the socket was not full"
    );
    silent.finds_no_complete_answer().await;
    let aborts = silent.aborts();
    assert_eq!(aborts.len(), 1, "{aborts:?}");
    assert!(
        aborts[0].ends_with(" cancelled by a forced runtime switch"),
        "{aborts:?}"
    );
}

// ── a request body that stops (CR-21) ───────────────────────────────────────────────────

/// A rig that ends a body after `idle` without data and holds at most `room` bytes of bodies.
async fn idle_rig(idle: Duration, room: u64) -> (Rig, Arc<BodyBudget>) {
    let budget = BodyBudget::new(room);
    let used = budget.clone();
    let rig = rig_adjusted(
        scenario("bd02-slow-stream.toml"),
        &[("A", fits())],
        None,
        |mut api| {
            api.bodies = budget;
            api.body_idle = idle;
            api
        },
    )
    .await;
    (rig, used)
}

/// A client that has sent the head of a POST of `declared` bytes, and `sent` of them.
async fn upload(rig: &Rig, path: &str, declared: usize, sent: &[u8]) -> tokio::net::TcpStream {
    use tokio::io::AsyncWriteExt;
    let mut client = tokio::net::TcpStream::connect(rig.base.trim_start_matches("http://"))
        .await
        .unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n\
         Content-Length: {declared}\r\n\r\n"
    );
    client.write_all(head.as_bytes()).await.unwrap();
    client.write_all(sent).await.unwrap();
    client
}

/// All that the server says before it closes.
async fn said(client: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut got = String::new();
    tokio::time::timeout(Duration::from_secs(20), client.read_to_string(&mut got))
        .await
        .expect("the connection stays open")
        .unwrap();
    got
}

fn assert_stopped(got: &str) {
    assert!(got.starts_with("HTTP/1.1 400 "), "{got}");
    assert!(got.contains("REQUEST_INVALID"), "{got}");
    assert!(got.contains("stopped arriving"), "{got}");
}

#[test]
fn the_daemons_body_idle_time_is_the_fixed_limit() {
    let (tx, _rx) = mpsc::channel(1);
    let api = ControlApi::new(Default::default(), String::new(), None, None, 0.0, 0.0, tx);
    let fixed = Duration::from_millis(crate::config::REQUEST_BODY_IDLE_MS);
    assert_eq!(api.unwrap().body_idle, fixed);
}

#[tokio::test]
async fn stalled_uploads_give_the_budget_back_after_the_idle_time() {
    let (rig, used) = idle_rig(Duration::from_secs(2), 80).await;
    let url = rig.url("/v1/chat/completions");
    let mut stalled = Vec::new();
    for _ in 0..8 {
        stalled.push(upload(&rig, "/v1/chat/completions", 100, &[b' '; 10]).await);
    }
    until(|| used.used() == 80).await;
    let full = chat(rig.http.clone(), url.clone(), chat_body(40)).await;
    assert_eq!(full.status(), 503);
    for client in &mut stalled {
        assert_stopped(&said(client).await);
    }
    assert_eq!(used.used(), 0);
    let after = chat(rig.http.clone(), url, chat_body(40)).await;
    assert_eq!(after.status(), 200);
}

/// The other routes that read a body: the helper routes and a JSON route.
#[tokio::test]
async fn a_stalled_body_is_ended_on_every_route_that_reads_one() {
    let (rig, used) = idle_rig(Duration::from_millis(300), 1 << 20).await;
    for path in ["/v1/embeddings", "/v1/rerank", "/v1/ensure"] {
        let mut client = upload(&rig, path, 100, b"{").await;
        assert_stopped(&said(&mut client).await);
    }
    assert_eq!(used.used(), 0);
}

#[tokio::test]
async fn a_slow_upload_that_still_sends_is_not_ended() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (rig, _used) = idle_rig(Duration::from_millis(600), 1 << 20).await;
    let body = chat_body(60);
    let mut client = upload(&rig, "/v1/chat/completions", body.len(), b"").await;
    // ten pieces 100 ms apart: longer than the idle time in all
    for piece in body.as_bytes().chunks(6) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.write_all(piece).await.unwrap();
    }
    let mut status = [0u8; 12];
    client.read_exact(&mut status).await.unwrap();
    assert_eq!(&status, b"HTTP/1.1 200");
}

/// The body time is a layer over the merged routers: an admin route on the Unix socket, served
/// as the daemon serves it, has it too.
#[tokio::test]
async fn a_stalled_body_is_ended_on_an_admin_route_on_the_unix_socket() {
    use crate::daemon::admin::{AdminCtx, ClientSettings, PeerCheckedUds, bind_socket, routes};
    use crate::daemon::server::{HostFacts, RuntimeModeName, Shared};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host = HostFacts {
        cpu_name: "cpu".into(),
        cpu_cores: 4,
        ram_total_gb: 8.0,
        gpu_name: "none".into(),
        vram_total_gb: 0.0,
        has_nvidia: false,
    };
    let ctx = AdminCtx {
        shared: Shared::new(host, RuntimeModeName::External),
        runtime: None,
        api: None,
        events_tx: mpsc::channel(1).0,
        upstream: crate::daemon::actions::Upstream {
            host: "127.0.0.1".into(),
            port: 9,
            infer_bearer: None,
            managed: false,
            service_name: "x".into(),
            router_ini: None,
        },
        settings: ClientSettings {
            host: "127.0.0.1".into(),
            port: 9,
            service_name: "x".into(),
            default_ngl: 0,
            default_ctx: 0,
            router_ini: None,
            term_grace_ms: 0,
            control_port: 0,
        },
        profiles: vec![],
        reload: None,
    };
    let (tx, _rx) = mpsc::channel(1);
    let mut api =
        ControlApi::new(Default::default(), String::new(), None, None, 0.0, 0.0, tx).unwrap();
    api.body_idle = Duration::from_millis(300);
    let app = app_with_admin(Arc::new(api), routes(Arc::new(ctx)), "admin-token".into()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.sock");
    let uds = PeerCheckedUds::new(
        bind_socket(&path).unwrap(),
        rustix::process::getuid().as_raw(),
    );
    let app = app.into_make_service_with_connect_info::<crate::proxy::auth::UdsPeer>();
    tokio::spawn(async move { axum::serve(uds, app).await });
    let mut client = tokio::net::UnixStream::connect(&path).await.unwrap();
    let head = "POST /admin/crash-dump HTTP/1.1\r\nHost: x\r\n\
                Content-Type: application/json\r\nContent-Length: 100\r\n\r\n{";
    client.write_all(head.as_bytes()).await.unwrap();
    let mut got = String::new();
    tokio::time::timeout(Duration::from_secs(20), client.read_to_string(&mut got))
        .await
        .expect("the connection stays open")
        .unwrap();
    assert_stopped(&got);
}

/// A body that cannot be read for another reason than its time or size says that reason.
#[tokio::test]
async fn a_malformed_body_is_400_with_the_reason_not_413() {
    use tokio::io::AsyncWriteExt;
    let rig = rig(scenario("bd02-slow-stream.toml"), &[("A", fits())], None).await;
    for path in ["/v1/chat/completions", "/v1/embeddings", "/v1/rerank"] {
        let mut client = tokio::net::TcpStream::connect(rig.base.trim_start_matches("http://"))
            .await
            .unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\nzz\r\n"
        );
        client.write_all(request.as_bytes()).await.unwrap();
        let got = said(&mut client).await;
        assert!(got.starts_with("HTTP/1.1 400 "), "{path}: {got}");
        assert!(got.contains("REQUEST_INVALID"), "{path}: {got}");
        assert!(got.contains("could not be read"), "{path}: {got}");
        assert!(got.contains("chunk size"), "{path}: {got}");
        assert!(!got.contains("max_body_bytes"), "{path}: {got}");
    }
}
