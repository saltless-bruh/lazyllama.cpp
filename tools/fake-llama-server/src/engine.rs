//! The fake llama-server HTTP surface: one fallback handler dispatching on (method, path).
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::Stream;
use tokio_stream::wrappers::ReceiverStream;

use crate::recorder::Recorder;
use crate::router_preset::Presets;
use crate::scenario::{Fault, ModelsShape, Scenario};
use crate::worker::{self, WorkerLoad, Workers};

/// How long a signalled model stays resident.
const UNLOAD_DELAY: Duration = Duration::from_millis(300);

/// What a `CrashAfter` fault does once its chunks are sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashMode {
    /// In-process: abort the HTTP connection.
    DropConnection,
    /// Binary: exit the process with status 101.
    ExitProcess,
}

pub(crate) struct Shared {
    pub(crate) scenario: Scenario,
    pub(crate) loaded: Mutex<Vec<String>>,
    /// Models whose load was accepted and never ends (`ModelSpec::never_loads`).
    pub(crate) loading: Mutex<Vec<String>>,
    /// Models told to unload that are still resident: the real router only signals the child.
    unloading: Mutex<Vec<String>>,
    presets: Presets,
    /// Models whose load ended in failure (`Scenario::fail_loads`).
    failed: Mutex<Vec<String>>,
    /// The child processes of `Scenario::worker_loads`.
    workers: Workers,
    pub(crate) recorder: Recorder,
    pub(crate) crash: CrashMode,
    /// Raw-chunk streams currently open (decremented when the body is dropped or finishes).
    pub(crate) in_flight: AtomicUsize,
}

impl Shared {
    pub(crate) fn new(scenario: Scenario, recorder: Recorder, crash: CrashMode) -> Arc<Self> {
        let loaded = scenario
            .models
            .iter()
            .filter(|m| m.loaded)
            .map(|m| m.id.clone())
            .collect();
        Arc::new(Self {
            unloading: Mutex::new(Vec::new()),
            failed: Mutex::new(Vec::new()),
            workers: Workers::default(),
            presets: Presets::new(
                scenario.models_preset.clone(),
                scenario.help.as_deref(),
                scenario.listing_override.clone(),
            ),
            scenario,
            loaded: Mutex::new(loaded),
            loading: Mutex::new(Vec::new()),
            recorder,
            crash,
            in_flight: AtomicUsize::new(0),
        })
    }

    pub(crate) fn load(&self, id: &str) {
        let mut l = self.loaded.lock().expect("loaded lock");
        if l.iter().any(|m| m == id) {
            return;
        }
        l.push(id.to_string());
        if let Some(max) = self.scenario.max_loaded {
            while l.len() > max {
                l.remove(0);
            }
        }
    }

    /// A load of a `worker_loads` model: it is listed `loading` while its worker says so.
    fn load_with_worker(self: &Arc<Self>, id: &str, how: WorkerLoad) {
        self.loading
            .lock()
            .expect("loading lock")
            .push(id.to_string());
        self.workers.dead(id);
        if how != WorkerLoad::Slow {
            return;
        }
        self.workers.live(id);
        let (st, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            worker::slow_load().await;
            st.loading
                .lock()
                .expect("loading lock")
                .retain(|m| *m != id);
            st.workers.reap(&id);
            st.load(&id);
        });
    }

    /// An unload of a model whose worker is dead: `true` when it was one.
    fn unload_worker(&self, id: &str) -> bool {
        match self.scenario.worker_loads.get(id) {
            Some(WorkerLoad::Dies) => {
                self.workers.reap(id);
                self.loading
                    .lock()
                    .expect("loading lock")
                    .retain(|m| m != id);
                self.failed
                    .lock()
                    .expect("failed lock")
                    .push(id.to_string());
                true
            }
            Some(WorkerLoad::DiesStuck) => true,
            _ => false,
        }
    }

    fn unload(&self, id: &str) {
        self.loaded.lock().expect("loaded lock").retain(|m| m != id);
    }

    fn is_resident(&self, id: &str) -> bool {
        self.loaded
            .lock()
            .expect("loaded lock")
            .iter()
            .any(|m| m == id)
            || self
                .loading
                .lock()
                .expect("loading lock")
                .iter()
                .any(|m| m == id)
    }

    /// Signal `id` to stop; it is gone `UNLOAD_DELAY` later.
    fn signal_unload(self: &Arc<Self>, id: &str) {
        self.unloading
            .lock()
            .expect("unloading lock")
            .push(id.to_string());
        let (st, id) = (self.clone(), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(UNLOAD_DELAY).await;
            // a later load of the same id ends the pending unload
            let mut pending = st.unloading.lock().expect("unloading lock");
            if let Some(at) = pending.iter().position(|m| *m == id) {
                pending.remove(at);
                st.unload(&id);
                st.loading
                    .lock()
                    .expect("loading lock")
                    .retain(|m| *m != id);
            }
        });
    }

    /// `GET /models?reload=1`: read the preset again and answer only when every running model
    /// whose section changed is unloaded.
    async fn reload_presets(self: &Arc<Self>) {
        if self.scenario.ignore_reload {
            return;
        }
        let changed: Vec<String> = self
            .presets
            .reload()
            .into_iter()
            .filter(|id| self.is_resident(id))
            .collect();
        for id in &changed {
            self.signal_unload(id);
        }
        while changed.iter().any(|id| self.is_resident(id)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(crate) fn known(&self, id: &str) -> bool {
        self.scenario.models.is_empty() || self.scenario.models.iter().any(|m| m.id == id)
    }
}

pub(crate) fn router(shared: Arc<Shared>) -> Router {
    Router::new().fallback(handle).with_state(shared)
}

async fn handle(State(st): State<Arc<Shared>>, req: Request) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let headers = req.headers().clone();
    if let Some(key) = &st.scenario.api_key
        && !st.scenario.ignore_api_key
        && path != "/health"
        && headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            != Some(format!("Bearer {key}").as_str())
    {
        return json_resp(
            401,
            json!({"error": {"code": 401, "message": "Invalid API Key", "type": "authentication_error"}}),
        );
    }
    let body = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    st.recorder.request(&method, &path, &query, &headers, &body);
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    if st.scenario.no_autoload
        && method == "POST"
        && path == "/v1/chat/completions"
        && let Some(model) = json["model"].as_str()
        && !st
            .loaded
            .lock()
            .expect("loaded lock")
            .iter()
            .any(|m| m == model)
    {
        st.recorder
            .record("autoload_refused", json!({ "model": model }));
        return json_resp(
            400,
            error_body(
                400,
                &format!("model '{model}' is not loaded and autoload is disabled"),
                "invalid_request_error",
            ),
        );
    }
    if path == "/v1/chat/completions"
        && st.scenario.routes.contains_key("POST /v1/chat/completions")
    {
        for line in &st.scenario.log_on_chat {
            eprintln!("{line}");
        }
    }
    if let Some(fault) = st.scenario.routes.get(&format!("{method} {path}")).cloned() {
        return apply_fault(&st, fault, &method, &path, &json).await;
    }
    if method == "GET"
        && let Some(resp) = replay(&st, &path)
    {
        return resp;
    }
    let reload = query
        .split('&')
        .any(|q| q.strip_prefix("reload=").is_some_and(|v| !v.is_empty()));
    if reload && method == "GET" && (path == "/models" || path == "/v1/models") {
        st.reload_presets().await;
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/health") => json_resp(200, json!({"status": "ok"})),
        ("GET", "/models") | ("GET", "/v1/models") => json_resp(200, models_body(&st)),
        ("POST", "/models/load") => load_unload(&st, &json, true),
        ("POST", "/models/unload") => load_unload(&st, &json, false),
        ("GET", "/metrics") => text_resp(200, "text/plain; version=0.0.4", metrics_body(&st)),
        ("GET", "/slots") => json_resp(200, json!([{"id": 0, "is_processing": false}])),
        ("POST", "/v1/chat/completions") => {
            for line in &st.scenario.log_on_chat {
                eprintln!("{line}");
            }
            chat(&st, &json)
        }
        ("POST", "/v1/embeddings") => json_resp(200, embeddings_body(&json)),
        ("POST", "/v1/rerank") => json_resp(200, rerank_body(&json)),
        _ => not_found(),
    }
}

async fn apply_fault(
    st: &Arc<Shared>,
    fault: Fault,
    method: &str,
    path: &str,
    json: &Value,
) -> Response {
    let is_chat = method == "POST" && path == "/v1/chat/completions";
    let stream = json["stream"].as_bool().unwrap_or(false);
    let model = json["model"].as_str().unwrap_or("fake").to_string();
    match fault {
        Fault::Status { code, body } => {
            let ct = if body.trim_start().starts_with('{') {
                "application/json"
            } else {
                "text/plain"
            };
            text_resp(code, ct, body)
        }
        Fault::HangBeforeHeaders => std::future::pending::<Response>().await,
        Fault::Chunks { items, delay_ms } if is_chat && stream => {
            st.load(&model);
            stream_body(
                st.clone(),
                path,
                sse_pieces(&model, &items, true),
                delay_ms,
                None,
                "text/event-stream",
            )
        }
        Fault::Chunks { items, delay_ms } if is_chat => {
            st.load(&model);
            tokio::time::sleep(Duration::from_millis(delay_ms * items.len() as u64)).await;
            while st
                .scenario
                .hold_reply_until
                .as_ref()
                .is_some_and(|g| !g.exists())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            json_resp(200, completion(&model, &items.concat()))
        }
        Fault::Chunks { items, delay_ms } => stream_body(
            st.clone(),
            path,
            items,
            delay_ms,
            None,
            "application/octet-stream",
        ),
        Fault::CrashAfter { chunks } => {
            let items = chat_items(st);
            let (pieces, ct) = if is_chat {
                (sse_pieces(&model, &items, false), "text/event-stream")
            } else {
                (items, "application/octet-stream")
            };
            stream_body(st.clone(), path, pieces, 0, Some(chunks), ct)
        }
        Fault::RawChunks {
            items,
            delay_ms,
            code,
            content_type,
            headers,
        } => raw_stream(
            st.clone(),
            path,
            items,
            delay_ms,
            code,
            &content_type,
            headers,
        ),
        Fault::Malformed if is_chat && stream => text_resp(
            200,
            "text/event-stream",
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"\n\n".into(),
        ),
        Fault::Malformed => text_resp(
            200,
            "application/json",
            "{\"object\":\"list\",\"data\":[".into(),
        ),
    }
}

fn chat(st: &Arc<Shared>, body: &Value) -> Response {
    let Some(model) = body["model"].as_str() else {
        return json_resp(
            400,
            error_body(400, "missing 'model'", "invalid_request_error"),
        );
    };
    if !st.known(model) {
        return json_resp(
            400,
            error_body(
                400,
                &format!("model '{model}' not found"),
                "invalid_request_error",
            ),
        );
    }
    st.load(model);
    let items = chat_items(st);
    if body["stream"].as_bool().unwrap_or(false) {
        stream_body(
            st.clone(),
            "/v1/chat/completions",
            sse_pieces(model, &items, true),
            0,
            None,
            "text/event-stream",
        )
    } else {
        json_resp(200, completion(model, &items.concat()))
    }
}

/// Default `POST /v1/embeddings` reply (a scenario route replaces it). The request is already
/// recorded by `handle`.
fn embeddings_body(req: &Value) -> Value {
    let model = req["model"].as_str().unwrap_or("fake");
    json!({
        "object": "list", "model": model,
        "data": [{"object": "embedding", "index": 0, "embedding": [0.25, -0.5, 0.125, 0.0]}],
        "usage": {"prompt_tokens": 1, "total_tokens": 1}
    })
}

/// Default `POST /v1/rerank` reply (a scenario route replaces it).
fn rerank_body(req: &Value) -> Value {
    let model = req["model"].as_str().unwrap_or("fake");
    json!({
        "object": "list", "model": model,
        "results": [{"index": 0, "relevance_score": 0.5}],
        "usage": {"prompt_tokens": 1, "total_tokens": 1}
    })
}

fn chat_items(st: &Shared) -> Vec<String> {
    st.scenario
        .chat_chunks
        .clone()
        .unwrap_or_else(|| vec!["Hello".into(), " from".into(), " fake".into()])
}

fn completion(model: &str, content: &str) -> Value {
    json!({
        "id": "chatcmpl-fake", "object": "chat.completion", "model": model,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

fn sse_pieces(model: &str, items: &[String], done: bool) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .map(|c| {
            let ev = json!({
                "id": "chatcmpl-fake", "object": "chat.completion.chunk", "model": model,
                "choices": [{"index": 0, "delta": {"content": c}, "finish_reason": null}]
            });
            format!("data: {ev}\n\n")
        })
        .collect();
    if done {
        out.push("data: [DONE]\n\n".into());
    }
    out
}

/// Stream `pieces` (sleeping `delay_ms` before each); crash after `crash_after` pieces.
/// A failed send means the client went away: record a disconnect and stop.
fn stream_body(
    st: Arc<Shared>,
    path: &str,
    pieces: Vec<String>,
    delay_ms: u64,
    crash_after: Option<usize>,
    content_type: &str,
) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let path = path.to_string();
    tokio::spawn(async move {
        let last = pieces.len().saturating_sub(1);
        for (i, piece) in pieces.into_iter().enumerate() {
            if i == last && !released(&st, &tx).await {
                st.recorder.disconnect(&path);
                return;
            }
            if crash_after == Some(i) {
                return crash(&st, &tx).await;
            }
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            if tx.send(Ok(Bytes::from(piece))).await.is_err() {
                st.recorder.disconnect(&path);
                return;
            }
        }
        if crash_after.is_some() {
            crash(&st, &tx).await;
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .expect("valid streaming response")
}

/// Wait for the scenario's `hold_stream_until` file. `false`: the client went away first.
async fn released(st: &Shared, tx: &mpsc::Sender<Result<Bytes, std::io::Error>>) -> bool {
    let Some(gate) = &st.scenario.hold_stream_until else {
        return true;
    };
    while !gate.exists() {
        tokio::select! {
            () = tx.closed() => return false,
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
    true
}

/// A body stream that reports its own end: normal completion or a drop (client went away).
struct Tracked {
    inner: ReceiverStream<Result<Bytes, std::io::Error>>,
    st: Arc<Shared>,
    path: String,
    finished: bool,
}

impl Stream for Tracked {
    type Item = Result<Bytes, std::io::Error>;
    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let r = std::pin::Pin::new(&mut self.inner).poll_next(cx);
        if let std::task::Poll::Ready(None) = r {
            self.finished = true;
        }
        r
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.st.in_flight.fetch_sub(1, Ordering::SeqCst);
        if !self.finished {
            self.st.recorder.disconnect(&self.path);
        }
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn raw_stream(
    st: Arc<Shared>,
    path: &str,
    items: Vec<String>,
    delay_ms: u64,
    code: u16,
    content_type: &str,
    headers: Vec<(String, String)>,
) -> Response {
    st.in_flight.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let path_s = path.to_string();
    let st2 = st.clone();
    tokio::spawn(async move {
        for (i, piece) in items.into_iter().enumerate() {
            if i > 0 && delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            if tx.send(Ok(Bytes::from(piece))).await.is_err() {
                return; // Tracked's Drop records the disconnect
            }
            st2.recorder.record(
                "chunk_sent",
                json!({ "path": path_s, "index": i, "t_unix_ms": unix_ms() }),
            );
        }
    });
    let mut b = Response::builder()
        .status(StatusCode::from_u16(code).unwrap_or(StatusCode::OK))
        .header(header::CONTENT_TYPE, content_type);
    for (k, v) in headers {
        b = b.header(k, v);
    }
    b.body(Body::from_stream(Tracked {
        inner: ReceiverStream::new(rx),
        st,
        path: path.to_string(),
        finished: false,
    }))
    .expect("valid streaming response")
}

async fn crash(st: &Shared, tx: &mpsc::Sender<Result<Bytes, std::io::Error>>) {
    st.recorder.record("crash", json!({}));
    tokio::time::sleep(Duration::from_millis(50)).await; // let already-sent pieces flush
    match st.crash {
        CrashMode::DropConnection => {
            let _ = tx
                .send(Err(std::io::Error::other(
                    "fake-llama-server: simulated crash",
                )))
                .await;
        }
        CrashMode::ExitProcess => std::process::exit(101),
    }
}

fn replay(st: &Shared, path: &str) -> Option<Response> {
    let dir = st.scenario.replay_from.as_ref()?;
    let (status, ct, bytes) = crate::record::replay_file(dir, path)?;
    Some(
        Response::builder()
            .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(bytes))
            .expect("valid replay response"),
    )
}

/// The loads that `hold_loads_until` held back have ended once its file exists.
fn release_held_loads(st: &Shared) {
    if !held_loads_ended(st) {
        return;
    }
    let ended: Vec<String> = {
        let mut loading = st.loading.lock().expect("loading lock");
        let hung = |id: &String| {
            st.scenario.worker_loads.contains_key(id)
                || st
                    .scenario
                    .models
                    .iter()
                    .any(|m| &m.id == id && m.never_loads)
        };
        let (keep, ended) = loading.drain(..).partition(hung);
        *loading = keep;
        ended
    };
    for id in ended {
        st.load(&id);
    }
}

fn held_loads_ended(st: &Shared) -> bool {
    st.scenario
        .hold_loads_until
        .as_ref()
        .is_none_or(|g| g.exists())
}

fn models_body(st: &Shared) -> Value {
    release_held_loads(st);
    let loaded = st.loaded.lock().expect("loaded lock").clone();
    let data: Vec<Value> = st
        .scenario
        .models
        .iter()
        .map(|m| {
            let state = if loaded.contains(&m.id) {
                "loaded"
            } else if st.loading.lock().expect("loading lock").contains(&m.id) {
                "loading"
            } else {
                "unloaded"
            };
            let mut status = match st.scenario.models_shape {
                ModelsShape::StatusObject => match st.presets.text(&m.id) {
                    Some(preset) => json!({ "value": state, "preset": preset }),
                    None => json!({ "value": state }),
                },
                ModelsShape::Legacy => json!(state),
            };
            if status.is_object() && st.failed.lock().expect("failed lock").contains(&m.id) {
                status["failed"] = json!(true);
                status["exit_code"] = json!(1);
            }
            json!({"id": m.id, "object": "model", "owned_by": "llamacpp", "status": status})
        })
        .collect();
    json!({"object": "list", "data": data})
}

fn load_unload(st: &Arc<Shared>, body: &Value, load: bool) -> Response {
    let Some(id) = body["model"].as_str() else {
        return json_resp(
            400,
            error_body(400, "missing 'model'", "invalid_request_error"),
        );
    };
    if !st.known(id) {
        return json_resp(
            404,
            error_body(404, &format!("model '{id}' not found"), "not_found_error"),
        );
    }
    let hung = st
        .scenario
        .models
        .iter()
        .any(|m| m.id == id && m.never_loads);
    // the real router: a load while the instance still runs is refused, an unload only signals
    let real = st.scenario.async_unload;
    if load && real && st.is_resident(id) {
        return json_resp(
            400,
            error_body(400, "model is already running", "invalid_request_error"),
        );
    }
    if let Some(how) = st.scenario.worker_loads.get(id).filter(|_| load) {
        st.load_with_worker(id, *how);
    } else if !load && st.unload_worker(id) {
        // the worker's own end was all there was to do
    } else if load && st.scenario.fail_loads.iter().any(|m| m == id) {
        st.failed.lock().expect("failed lock").push(id.to_string());
    } else if load && (hung || !held_loads_ended(st)) {
        st.loading
            .lock()
            .expect("loading lock")
            .push(id.to_string());
    } else if load {
        st.load(id)
    } else if real {
        st.signal_unload(id)
    } else {
        st.unload(id)
    }
    json_resp(200, json!({"success": true}))
}

fn metrics_body(st: &Shared) -> String {
    let n = st.loaded.lock().expect("loaded lock").len();
    format!(
        "# HELP llamacpp:requests_processing Number of requests processing.\n\
         # TYPE llamacpp:requests_processing gauge\n\
         llamacpp:requests_processing 0\n\
         llamacpp:models_loaded {n}\n"
    )
}

pub(crate) fn error_body(code: u16, message: &str, kind: &str) -> Value {
    json!({"error": {"code": code, "message": message, "type": kind}})
}

fn not_found() -> Response {
    json_resp(404, error_body(404, "File Not Found", "not_found_error"))
}

pub(crate) fn json_resp(code: u16, v: Value) -> Response {
    text_resp(code, "application/json", v.to_string())
}

pub(crate) fn text_resp(code: u16, content_type: &str, body: String) -> Response {
    Response::builder()
        .status(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .expect("valid response parts")
}
