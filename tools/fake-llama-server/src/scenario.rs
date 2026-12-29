//! Scenario: the data a test (or `FAKE_SCENARIO` TOML) gives the fake runtime.
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::worker::WorkerLoad;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    #[serde(default)]
    pub models_shape: ModelsShape,
    /// Like llama-server `--models-max`: loading beyond this evicts the oldest.
    #[serde(default)]
    pub max_loaded: Option<usize>,
    /// Content pieces of the default chat reply (default: "Hello", " from", " fake").
    #[serde(default)]
    pub chat_chunks: Option<Vec<String>>,
    /// Directory of an R0 capture; GET endpoints found there are served from it.
    #[serde(default)]
    pub replay_from: Option<PathBuf>,
    #[serde(default)]
    pub oom: Option<OomRule>,
    /// Binary only: after binding, spawn one child copy of this process that stays alive until
    /// killed and print `FAKE_WORKER <pid>` (a llama-server router with a model worker).
    #[serde(default)]
    pub fork_worker: bool,
    #[serde(default)]
    pub models: Vec<ModelSpec>,
    /// Faults keyed by `"METHOD /path"`, e.g. `"POST /v1/chat/completions"`.
    #[serde(default)]
    pub routes: HashMap<String, Fault>,
    /// Like llama-server `--api-key`: every route but `/health` needs `Bearer <key>`. The binary
    /// sets it from its argv; scenario files may set it too.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Like llama-server `--no-models-autoload`: a chat request for a model that is not loaded
    /// is refused (and recorded as `autoload_refused`) instead of loading it. The binary sets
    /// it from its argv; scenario files may set it too.
    #[serde(default)]
    pub no_autoload: bool,
    /// Like llama-server `--models-preset`: the preset is cached at start and read again only on
    /// `GET /models?reload=1`. The binary sets it from its argv.
    #[serde(default)]
    pub models_preset: Option<PathBuf>,
    /// The real router's timing: `POST /models/unload` only signals (the model is gone a moment
    /// later) and `POST /models/load` of a model whose instance still runs is a 400. Off by
    /// default: a scenario asks for it.
    #[serde(default)]
    pub async_unload: bool,
    /// The `--help` text the fake serves; the preset keys are listed by its spellings. The binary
    /// sets it.
    #[serde(default)]
    pub help: Option<String>,
    /// Values the router's own command line gives: they win over the preset in the listing.
    #[serde(default)]
    pub listing_override: BTreeMap<String, String>,
    /// `?reload=1` is accepted and does nothing (a build without the reread).
    #[serde(default)]
    pub ignore_reload: bool,
    /// `POST /models/load` of these is accepted and the child then dies: `failed` in the listing.
    #[serde(default)]
    pub fail_loads: Vec<String>,
    /// What the worker process of `POST /models/load` of each of these does.
    #[serde(default)]
    pub worker_loads: BTreeMap<String, WorkerLoad>,
    /// A server that does not check keys, although it is given one. Off by default.
    #[serde(default)]
    pub ignore_api_key: bool,
    /// A `chunks` stream (and the default chat stream) holds back its last piece (for a chat,
    /// `[DONE]`) until this file exists, so a test decides when the stream ends. A client that
    /// goes away ends the wait. Off by default.
    #[serde(default)]
    pub hold_stream_until: Option<PathBuf>,
    /// A `chunks` chat that does not stream is answered only once this file exists (after its
    /// delay), so a test decides when a warm-up load ends. Off by default.
    #[serde(default)]
    pub hold_reply_until: Option<PathBuf>,
    /// `POST /models/load` is accepted and the model stays `loading` until this file exists, so
    /// a test decides when a load ends. Off by default.
    #[serde(default)]
    pub hold_loads_until: Option<PathBuf>,
    /// Binary only: lines printed to stderr at each chat request. Off by default.
    #[serde(default)]
    pub log_on_chat: Vec<String>,
    /// Binary only: SIGTERM is caught and does nothing, so only SIGKILL ends the fake. Off by
    /// default.
    #[serde(default)]
    pub ignore_sigterm: bool,
    /// Binary only: stay alive and never listen on the port. Off by default.
    #[serde(default)]
    pub no_listen: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSpec {
    pub id: String,
    #[serde(default)]
    pub loaded: bool,
    /// `POST /models/load` is accepted, but the model stays `loading` for ever (a hung load).
    #[serde(default)]
    pub never_loads: bool,
}

/// How `/models` and `/v1/models` report load state.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelsShape {
    /// Current upstream router: `"status": {"value": "loaded"}`.
    #[default]
    StatusObject,
    /// What LazyLlama's `router_loaded()` reads at c89f278: `"status": "loaded"`.
    Legacy,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Fault {
    /// Reply with this status and body (JSON content type when the body starts with `{`).
    Status {
        code: u16,
        #[serde(default)]
        body: String,
    },
    /// Stream these pieces with a delay before each (chat: content deltas as SSE).
    Chunks { items: Vec<String>, delay_ms: u64 },
    /// Accept the request and never send headers.
    HangBeforeHeaders,
    /// Send this many pieces, then crash (drop the connection, or exit the binary).
    CrashAfter { chunks: usize },
    /// 200 with a truncated JSON body or broken SSE framing.
    Malformed,
    /// Stream these byte pieces verbatim (no SSE wrapping): the first immediately, then `delay_ms`
    /// before each later piece. Records `chunk_sent {index, t_unix_ms}` per piece.
    RawChunks {
        items: Vec<String>,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default = "default_200")]
        code: u16,
        #[serde(default = "default_sse")]
        content_type: String,
        /// Extra response headers (the proxy must drop the hop-by-hop ones among them).
        #[serde(default)]
        headers: Vec<(String, String)>,
    },
}

fn default_200() -> u16 {
    200
}

fn default_sse() -> String {
    "text/event-stream".into()
}

/// Binary only: exit at startup with llama.cpp-style OOM text when `arg`'s value > `gt`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OomRule {
    pub arg: String,
    pub gt: u64,
}

impl Scenario {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// Parse a scenario file; a relative `replay_from` is resolved against the file's directory.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let mut s = Self::from_toml(&text)?;
        if let Some(r) = s.replay_from.as_ref().filter(|r| r.is_relative()) {
            s.replay_from = Some(path.parent().unwrap_or(Path::new(".")).join(r));
        }
        Ok(s)
    }

    pub fn with_model(mut self, id: &str, loaded: bool) -> Self {
        self.models.push(ModelSpec {
            id: id.to_string(),
            loaded,
            never_loads: false,
        });
        self
    }

    pub fn with_shape(mut self, shape: ModelsShape) -> Self {
        self.models_shape = shape;
        self
    }

    pub fn with_max_loaded(mut self, n: usize) -> Self {
        self.max_loaded = Some(n);
        self
    }

    pub fn with_fault(mut self, route: &str, fault: Fault) -> Self {
        self.routes.insert(route.to_string(), fault);
        self
    }

    pub fn with_chat_chunks(mut self, pieces: &[&str]) -> Self {
        self.chat_chunks = Some(pieces.iter().map(|p| p.to_string()).collect());
        self
    }

    pub fn with_replay(mut self, dir: impl Into<PathBuf>) -> Self {
        self.replay_from = Some(dir.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies: REQ-TST-011/AC1
    #[test]
    fn toml_scenario_parses_every_field() {
        let s = Scenario::from_toml(
            r#"
models_shape = "legacy"
max_loaded = 1
chat_chunks = ["a", "b"]
[oom]
arg = "--ctx-size"
gt = 65536
[[models]]
id = "A"
loaded = true
[routes."GET /health"]
kind = "status"
code = 500
body = "down"
[routes."POST /v1/chat/completions"]
kind = "chunks"
items = ["x"]
delay_ms = 10
"#,
        )
        .unwrap();
        assert_eq!(s.models_shape, ModelsShape::Legacy);
        assert_eq!(s.max_loaded, Some(1));
        assert_eq!(s.chat_chunks, Some(vec!["a".to_string(), "b".to_string()]));
        assert_eq!(
            s.oom,
            Some(OomRule {
                arg: "--ctx-size".into(),
                gt: 65536
            })
        );
        assert_eq!(s.models[0].id, "A");
        assert!(s.models[0].loaded);
        assert_eq!(
            s.routes["GET /health"],
            Fault::Status {
                code: 500,
                body: "down".into()
            }
        );
        assert_eq!(
            s.routes["POST /v1/chat/completions"],
            Fault::Chunks {
                items: vec!["x".into()],
                delay_ms: 10
            }
        );
    }

    /// Verifies: REQ-TST-011/AC1
    #[test]
    fn fork_worker_defaults_to_false_and_parses_true() {
        assert!(!Scenario::from_toml("").unwrap().fork_worker);
        assert!(
            Scenario::from_toml("fork_worker = true")
                .unwrap()
                .fork_worker
        );
    }

    /// Verifies: REQ-TST-011/AC1
    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Scenario::from_toml("modelz = []").is_err());
    }

    /// Verifies: REQ-TST-011/AC1
    #[test]
    fn relative_replay_dir_resolves_against_the_scenario_file() {
        let dir = std::env::temp_dir().join(format!("fake-scn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.toml");
        std::fs::write(&file, "replay_from = \"cap\"\n").unwrap();
        assert_eq!(
            Scenario::from_file(&file).unwrap().replay_from,
            Some(dir.join("cap"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
