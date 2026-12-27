#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.19: `POST /v1/embeddings` and `POST /v1/rerank` (REQ-PRX-021), through the real daemon,
//! the real guard and `fake-llama-server`. Each runtime has its own record file, so a test sees
//! which process got what.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::{Gate, fake_bin, fake_nvidia_smi};
use reqwest::{Method, RequestBuilder, Response};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};

const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(25);
const KEY: &str = "infer-secret";

/// Spaces and key order that a re-serialization would not keep.
const ANSWER: &str = "{\"object\":\"list\",  \"data\":[ {\"index\":0,\"embedding\":[0.25,-0.5]} ],\"model\":\"embed\"}\n";
const ASK: &str = "{ \"input\": \"s3cret-words\",   \"model\":\"embed\", \"x\": 1.50 }";

fn upstream_fixture(file: &str) -> String {
    let dir = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/upstream/8cef8201a"
    );
    std::fs::read_to_string(format!("{dir}/{file}")).unwrap()
}

fn qp(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

/// One fake runtime on disk, with its own scenario and record.
struct FakeRt {
    dir: PathBuf,
}

impl FakeRt {
    fn new(root: &Path, name: &str, scenario: &str) -> FakeRt {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(fake_bin(), dir.join("llama-server")).unwrap();
        for file in ["help.txt", "version.txt"] {
            std::fs::write(dir.join(file), upstream_fixture(file)).unwrap();
        }
        std::fs::write(dir.join("scenario.toml"), scenario).unwrap();
        std::fs::write(dir.join("record.jsonl"), "").unwrap();
        FakeRt { dir }
    }

    fn table(&self, id: &str) -> String {
        format!(
            "[runtimes.{id}]\ntype = \"llama.cpp\"\nserver = {}\n\
             env = {{ FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {}, FAKE_SCENARIO = {}, \
             FAKE_RECORD = {} }}\n\n",
            qp(&self.dir.join("llama-server")),
            qp(&self.dir.join("help.txt")),
            qp(&self.dir.join("version.txt")),
            qp(&self.dir.join("scenario.toml")),
            qp(&self.dir.join("record.jsonl")),
        )
    }

    fn records(&self, kind: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("record.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["kind"] == kind)
            .collect()
    }

    fn requests(&self, path: &str) -> Vec<Value> {
        let mut all = self.records("request");
        all.retain(|r| r["path"] == path && r["method"] == "POST");
        all
    }
}

/// What a site is made of. A scenario is the text of the fake's TOML.
#[derive(Default)]
struct Setup<'a> {
    main: &'a str,
    embed: &'a str,
    rank: &'a str,
    /// Which of the helpers `embed` and `rank` are configured.
    no_embed: bool,
    no_rank: bool,
    /// The model file of `rank` is not there.
    rank_model_missing: bool,
    daemon_keys: &'a str,
}

/// A running daemon, its runtimes and its helpers. The daemon drops first.
struct Site {
    d: DaemonProc,
    http: reqwest::Client,
    r1: FakeRt,
    e: FakeRt,
    k: FakeRt,
    root: ShortDir,
    _smi: ShortDir,
}

fn route(path: &str, fault: &str) -> String {
    format!("[routes.\"POST {path}\"]\n{fault}\n")
}

/// Answer 200 with `ANSWER`, byte for byte.
fn fixed(path: &str) -> String {
    route(
        path,
        &format!("kind = \"status\"\ncode = 200\nbody = {ANSWER:?}"),
    )
}

/// Stream `items` with `delay_ms` between them.
fn raw(path: &str, items: &[&str], delay_ms: u64, more: &str) -> String {
    route(
        path,
        &format!("kind = \"raw_chunks\"\nitems = {items:?}\ndelay_ms = {delay_ms}\n{more}"),
    )
}

async fn until<T>(
    what: &str,
    log: impl Fn() -> String,
    mut f: impl AsyncFnMut() -> Option<T>,
) -> T {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < end, "{what} within {WAIT:?}\n{}", log());
        tokio::time::sleep(POLL).await;
    }
}

/// The config of a site, and the port of its daemon.
fn config(s: &Setup<'_>, root: &ShortDir, [r1, r2, e, k]: [&FakeRt; 4]) -> (u16, String) {
    let model = root.0.join("m.gguf");
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&[0u8; 28]);
    std::fs::write(&model, bytes).unwrap();
    let helper = |id: &str, role: &str, rt: &str, model: &Path| {
        format!(
            "[helpers.{id}]\nrole = \"{role}\"\nruntime = \"{rt}\"\nmodel = {}\nport = {}\n\n",
            qp(model),
            free_port()
        )
    };
    let mut helpers = String::new();
    if !s.no_embed {
        helpers += &helper("embed", "embedding", "e", &model);
    }
    if !s.no_rank {
        let missing = root.0.join("not-there.gguf");
        let m = if s.rank_model_missing {
            &missing
        } else {
            &model
        };
        helpers += &helper("rank", "rerank", "k", m);
    }
    let profile = |id: &str, rt: &str| {
        format!(
            "[profiles.{id}]\nruntime = \"{rt}\"\nmodel = {}\nest_vram_gb = 0.1\n\
             est_ram_gb = 0.1\n\n",
            qp(&model)
        )
    };
    let (control, upstream) = (free_port(), free_port());
    let security = if s.daemon_keys.is_empty() {
        "require_auth = false\n"
    } else {
        s.daemon_keys
    };
    let config = format!(
        "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"r1\"\n\
         service_name = \"lazyllama-test-none\"\nmax_body_bytes = 3000000\n\n\
         [security]\n{security}\n[upstream]\nport = {upstream}\n\n\
         [oracle]\nreserve_vram_gb = 0.0\nreserve_ram_gb = 0.0\n\n{}{}{}{}{}{}{}{helpers}",
        r1.table("r1"),
        r2.table("r2"),
        e.table("e"),
        k.table("k"),
        profile("A", "r1"),
        profile("H", "r1"),
        profile("B", "r2"),
    );
    (control, config)
}

impl Site {
    async fn start(s: Setup<'_>) -> Site {
        let root = ShortDir::new("ph");
        let main = format!(
            "{}[[models]]\nid = \"A\"\n\n[[models]]\nid = \"H\"\nnever_loads = true\n",
            s.main
        );
        let r1 = FakeRt::new(&root.0, "r1", &main);
        let r2 = FakeRt::new(&root.0, "r2", &main);
        let e = FakeRt::new(&root.0, "e", s.embed);
        let k = FakeRt::new(&root.0, "k", s.rank);
        let (control, config) = config(&s, &root, [&r1, &r2, &e, &k]);
        let smi = fake_nvidia_smi(&[1000]);
        let path = format!(
            "{}:{}",
            smi.0.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        // a proxy of the environment must not see helper traffic
        let dead = format!("http://127.0.0.1:{}", free_port());
        let state = root.0.join("state").display().to_string();
        let data = root.0.join("data").display().to_string();
        let d = DaemonProc::start_config(
            control,
            &config,
            &[
                ("PATH", &path),
                ("XDG_STATE_HOME", &state),
                ("XDG_DATA_HOME", &data),
                ("HTTP_PROXY", &dead),
                ("ALL_PROXY", &dead),
                ("KEY_APP", KEY),
            ],
        );
        assert_eq!(d.wait_healthz(WAIT).await, 200, "{}", d.log());
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let site = Site {
            d,
            http,
            r1,
            e,
            k,
            root,
            _smi: smi,
        };
        if !s.no_embed {
            site.helper_is("embed", "ready").await;
        }
        if !s.no_rank {
            let want = if s.rank_model_missing {
                "unavailable"
            } else {
                "ready"
            };
            site.helper_is("rank", want).await;
        }
        site
    }

    async fn status(&self) -> Value {
        let r = self
            .http
            .get(self.d.url("/v1/status"))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap();
        r.json().await.unwrap()
    }

    async fn helper_is(&self, id: &str, state: &str) -> Value {
        until(
            &format!("helper {id} {state}"),
            || self.d.log(),
            async || {
                let h = self.status().await["helpers"][id].clone();
                (h["state"] == state).then_some(h)
            },
        )
        .await
    }

    fn post(&self, path: &str, body: &str) -> RequestBuilder {
        self.http
            .request(Method::POST, self.d.url(path))
            .header("content-type", "application/json")
            .body(body.to_string())
            .timeout(WAIT)
    }

    fn ask(&self, path: &str, model: &str) -> RequestBuilder {
        self.post(path, &json!({ "model": model, "input": "x" }).to_string())
    }
}

async fn error_of(r: Response) -> (u16, String, String) {
    let status = r.status().as_u16();
    let v: Value = r.json().await.unwrap();
    assert!(v["error"]["request_id"].is_string(), "{v}");
    let text = |k: &str| v["error"][k].as_str().unwrap().to_string();
    (status, text("code"), text("message"))
}

async fn code_of(r: RequestBuilder) -> (u16, String) {
    let (status, code, _) = error_of(r.send().await.unwrap()).await;
    (status, code)
}

fn answered(status: u16, code: &str) -> (u16, String) {
    (status, code.to_string())
}

/// Verifies: REQ-PRX-021/AC1, REQ-PRX-002/AC1, REQ-PRX-003/AC1, REQ-PRX-004/AC1, REQ-PRX-004/AC2, REQ-SEC-009/AC1
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embeddings_and_rerank_are_byte_exact_with_auth() {
    let embed = fixed("/v1/embeddings");
    let rank = raw(
        "/v1/rerank",
        &["{\"results\": ", " [] }\n"],
        4000,
        "code = 422\ncontent_type = \"application/x-rank\"\n\
         headers = [[\"cache-control\", \"no-store\"], [\"keep-alive\", \"timeout=5\"]]",
    );
    let site = Site::start(Setup {
        embed: &embed,
        rank: &rank,
        daemon_keys: "[[security.keys]]\nlabel = \"app\"\nscope = \"inference\"\nenv = \"KEY_APP\"\n",
        ..Setup::default()
    })
    .await;

    for path in ["/v1/embeddings", "/v1/rerank"] {
        let none = code_of(site.ask(path, "embed")).await;
        assert_eq!(none, answered(401, "AUTH_REQUIRED"), "{path}");
        let wrong = code_of(site.ask(path, "embed").bearer_auth("nope")).await;
        assert_eq!(wrong, answered(401, "AUTH_REQUIRED"), "{path}");
    }
    assert!(site.e.requests("/v1/embeddings").is_empty());

    let r = site
        .post("/v1/embeddings", ASK)
        .bearer_auth(KEY)
        .header("cookie", "session=1")
        .header("proxy-authorization", "Basic abc")
        .header("x-api-key", KEY)
        .header("x-request-id", "req-7")
        .header("x-mine", "kept")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-request-id"], "req-7");
    assert_eq!(r.headers()["content-type"], "application/json");
    assert_eq!(r.text().await.unwrap(), ANSWER);
    let seen = site.e.requests("/v1/embeddings");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["body"], ASK);
    // the fake refuses any key but its own, so the helper's key replaced the client's
    assert_eq!(seen[0]["has_authorization"], true, "{seen:?}");
    let headers = &seen[0]["headers"];
    assert_eq!(headers["x-mine"], "kept", "{headers}");
    assert_eq!(headers["x-request-id"], "req-7", "{headers}");
    assert!(headers["cookie"].is_null(), "{headers}");
    assert!(headers["proxy-authorization"].is_null(), "{headers}");
    assert!(headers["x-api-key"].is_null(), "{headers}");

    // status, headers and chunks as they come
    let started = Instant::now();
    let mut r = site
        .ask("/v1/rerank", "rank")
        .bearer_auth(KEY)
        .header("x-api-key", KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422);
    assert_eq!(r.headers()["content-type"], "application/x-rank");
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert!(r.headers().get("keep-alive").is_none(), "{:?}", r.headers());
    assert!(r.headers().contains_key("x-request-id"));
    let first = r.chunk().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), b"{\"results\": ");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the first chunk waited for the second"
    );
    let second = r.chunk().await.unwrap().unwrap();
    assert_eq!(second.as_ref(), b" [] }\n");
    assert!(r.chunk().await.unwrap().is_none());
    let seen = site.k.requests("/v1/rerank");
    assert!(seen[0]["headers"]["x-api-key"].is_null(), "{seen:?}");

    // one request line each, with the helper and the client, and neither body nor key
    let log = site.d.log();
    for (path, id) in [("/v1/embeddings", "embed"), ("/v1/rerank", "rank")] {
        let line = |l: &&str| {
            l.contains(&format!("POST {path} client=app")) && l.contains(&format!("helper={id}"))
        };
        assert!(log.lines().any(|l| line(&l)), "{path}: {log}");
        let key = site
            .d
            .runtime_dir()
            .join(format!("lazyllama/helper-{id}.key"));
        let key = std::fs::read_to_string(key).unwrap();
        assert!(!log.contains(key.trim()), "the helper key is in the log");
    }
    assert!(!log.contains("s3cret-words"), "a body is in the log");
    assert!(!log.contains(KEY), "the client key is in the log");
}

/// Verifies: REQ-PRX-021/AC2
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_or_wrong_role_404() {
    let site = Site::start(Setup::default()).await;
    let missing = answered(404, "MODEL_NOT_FOUND");
    for (path, model) in [
        ("/v1/embeddings", "rank"),
        ("/v1/rerank", "embed"),
        ("/v1/embeddings", "nobody"),
        ("/v1/embeddings", "EMBED"),
        // a profile is not a helper
        ("/v1/rerank", "A"),
    ] {
        assert_eq!(
            code_of(site.ask(path, model)).await,
            missing,
            "{path} {model}"
        );
    }
    assert!(site.e.requests("/v1/embeddings").is_empty());
    assert!(site.k.requests("/v1/rerank").is_empty());

    // a body that is not usable is answered as the chat route answers it
    for body in [
        "not json",
        "[1]",
        "{}",
        "{\"model\": 3}",
        "{\"model\": \"\"}",
    ] {
        let chat = error_of(
            site.post("/v1/chat/completions", body)
                .send()
                .await
                .unwrap(),
        )
        .await;
        let embed = error_of(site.post("/v1/embeddings", body).send().await.unwrap()).await;
        assert_eq!(
            (embed.0, embed.1.as_str()),
            (400, "REQUEST_INVALID"),
            "{body}"
        );
        assert_eq!(embed, chat, "{body}");
    }
    // the limit of the config, above the 2 MB of the web framework
    let pad = "a".repeat(2_500_000);
    let big = format!("{{\"model\":\"embed\",\"input\":\"{pad}\"}}");
    let r = site.post("/v1/embeddings", &big).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(site.e.requests("/v1/embeddings")[0]["body"], big.as_str());
    let pad = "a".repeat(3_000_000);
    let too_big = format!("{{\"model\":\"nobody\",\"input\":\"{pad}\"}}");
    let got = code_of(site.post("/v1/embeddings", &too_big)).await;
    assert_eq!(got, answered(413, "PAYLOAD_TOO_LARGE"));
}

/// Verifies: REQ-PRX-021/AC2, REQ-PRX-020/AC1
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_helper_of_role_endpoint_not_supported() {
    let none = answered(404, "ENDPOINT_NOT_SUPPORTED");
    let site = Site::start(Setup {
        no_rank: true,
        ..Setup::default()
    })
    .await;
    for model in ["embed", "rank", "nobody"] {
        assert_eq!(
            code_of(site.ask("/v1/rerank", model)).await,
            none,
            "{model}"
        );
    }
    drop(site);
    let site = Site::start(Setup {
        no_embed: true,
        no_rank: true,
        ..Setup::default()
    })
    .await;
    for path in ["/v1/embeddings", "/v1/rerank"] {
        assert_eq!(code_of(site.ask(path, "embed")).await, none, "{path}");
    }
}

/// Verifies: REQ-PRX-021/AC1
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_that_is_not_usable_answers_503_with_its_state_and_reason() {
    let site = Site::start(Setup {
        rank_model_missing: true,
        ..Setup::default()
    })
    .await;
    let r = site.ask("/v1/rerank", "rank").send().await.unwrap();
    let (status, code, message) = error_of(r).await;
    assert_eq!(
        (status, code.as_str()),
        (503, "RUNTIME_UNHEALTHY"),
        "{message}"
    );
    assert!(message.contains("unavailable"), "{message}");
    let reason = site.status().await["helpers"]["rank"]["reason"].clone();
    assert!(message.contains(reason.as_str().unwrap()), "{message}");
    let root = site.root.0.display().to_string();
    assert!(!message.contains(&root), "a host path: {message}");
    let line = "POST /v1/rerank client=anonymous status=503 helper=rank";
    let log = site.d.log();
    assert!(log.contains(line), "{log}");
    // a name that no helper has is the client's own text: not in the line
    let r = site
        .ask("/v1/rerank", "x\nfake status=200")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    assert!(!site.d.log().contains("fake status"), "{}", site.d.log());
}

/// Verifies: REQ-PRX-021/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helper_request_completes_during_main_load() {
    let gate = Gate::new();
    let main = gate.scenario();
    let site = Site::start(Setup {
        main: &main,
        no_rank: true,
        ..Setup::default()
    })
    .await;
    let served = async |when: &str| {
        let r = site
            .ask("/v1/embeddings", "embed")
            .timeout(Duration::from_secs(10));
        let r = r.send().await.unwrap_or_else(|e| panic!("{when}: {e}"));
        assert_eq!(r.status(), 200, "{when}");
        r.bytes().await.unwrap();
    };
    let chat = |model: &str| {
        let body = json!({ "model": model, "messages": [], "stream": true }).to_string();
        site.post("/v1/chat/completions", &body)
    };

    // a stream of the main runtime that a switch waits for
    let mut stream = chat("A").send().await.unwrap();
    assert_eq!(stream.status(), 200);
    stream.chunk().await.unwrap().unwrap();
    let mut switch = tokio::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"));
    switch
        .arg("--config")
        .arg(site.d.config_path())
        .args(["runtime", "use", "r2"])
        .env("HOME", &site.d.home.0)
        .env("XDG_RUNTIME_DIR", site.d.runtime_dir())
        .env_remove("XDG_CONFIG_HOME")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut switch = switch.spawn().unwrap();
    // the CLI says that it waits; then it sends the switch, which holds the load lock and waits
    let mut said = BufReader::new(switch.stdout.take().unwrap()).lines();
    loop {
        let line = tokio::time::timeout(WAIT, said.next_line()).await.unwrap();
        if line
            .unwrap()
            .expect("no wait")
            .contains("waiting for the active streams")
        {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    served("while a switch waits for a stream").await;
    assert!(
        switch.try_wait().unwrap().is_none(),
        "the switch did not wait"
    );
    gate.release();
    while stream.chunk().await.unwrap().is_some() {}
    let done = tokio::time::timeout(WAIT, switch.wait()).await.unwrap();
    assert!(done.unwrap().success(), "{}", site.d.log());
    let code = tokio::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
        .arg("--config")
        .arg(site.d.config_path())
        .args(["runtime", "use", "r1"])
        .env("HOME", &site.d.home.0)
        .env("XDG_RUNTIME_DIR", site.d.runtime_dir())
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .await
        .unwrap();
    assert!(code.status.success(), "{}", site.d.log());

    // a load that hangs, with the load lock held
    let hung = tokio::spawn(chat("H").send());
    until(
        "the main load is under way",
        || site.d.log(),
        async || {
            let loads = site.r1.requests("/models/load");
            loads
                .iter()
                .any(|r| r["body"].as_str().unwrap().contains("\"H\""))
                .then_some(())
        },
    )
    .await;
    served("while a main load hangs").await;
    assert!(!hung.is_finished(), "the load did not hang");
    hung.abort();

    // the main runtime down
    let token =
        std::fs::read_to_string(site.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = site
        .http
        .post(site.d.url("/admin/runtime/emergency-stop"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "{r:?}");
    let (down, _) = code_of(chat("A")).await;
    assert!(down >= 500, "the main runtime is still up");
    served("while the main runtime is down").await;
}

/// `lazyllama runtime use <id>` against the daemon of `site`.
fn runtime_use(site: &Site, id: &str) -> tokio::process::Command {
    let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"));
    cli.arg("--config")
        .arg(site.d.config_path())
        .args(["runtime", "use", id])
        .env("HOME", &site.d.home.0)
        .env("XDG_RUNTIME_DIR", site.d.runtime_dir())
        .env_remove("XDG_CONFIG_HOME")
        .kill_on_drop(true);
    cli
}

/// Verifies: REQ-PRX-021/AC3
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_stream_and_a_main_start_do_not_wait_for_each_other() {
    let embed = raw("/v1/embeddings", &["one", "two"], 60_000, "");
    let site = Site::start(Setup {
        embed: &embed,
        no_rank: true,
        ..Setup::default()
    })
    .await;

    let mut open = site.ask("/v1/embeddings", "embed").send().await.unwrap();
    open.chunk().await.unwrap().unwrap();
    let done = tokio::time::timeout(WAIT, runtime_use(&site, "r2").output()).await;
    let done = done
        .expect("the switch waited for a helper stream")
        .unwrap();
    assert!(done.status.success(), "{done:?}\n{}", site.d.log());
    assert!(
        site.e.records("disconnect").is_empty(),
        "the stream was cut"
    );
    drop(open);

    // r1 starts and never gets healthy
    let slow = route("/health", "kind = \"status\"\ncode = 503").replace("POST", "GET");
    std::fs::write(site.root.0.join("r1/scenario.toml"), slow).unwrap();
    let probes = || site.r1.records("request").len();
    let before = probes();
    let mut switch = runtime_use(&site, "r1").spawn().unwrap();
    until(
        "the main start probes its health",
        || site.d.log(),
        async || (probes() > before).then_some(()),
    )
    .await;
    let r = site
        .ask("/v1/rerank", "embed")
        .timeout(Duration::from_secs(10));
    assert_eq!(code_of(r).await, answered(404, "ENDPOINT_NOT_SUPPORTED"));
    let mut r = site.ask("/v1/embeddings", "embed").send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.chunk().await.unwrap().unwrap().as_ref(), b"one");
    assert!(switch.try_wait().unwrap().is_none(), "the start had ended");
}

/// Verifies: REQ-PRX-021/AC1, REQ-PRX-006/AC1
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_or_cut_helper_request_does_not_hang() {
    let embed = raw("/v1/embeddings", &["one", "two"], 60_000, "");
    let rank = route("/v1/rerank", "kind = \"hang_before_headers\"");
    let site = Site::start(Setup {
        embed: &embed,
        rank: &rank,
        ..Setup::default()
    })
    .await;

    // the client goes away: the helper sees its connection close
    let mut r = site.ask("/v1/embeddings", "embed").send().await.unwrap();
    r.chunk().await.unwrap().unwrap();
    assert!(site.e.records("disconnect").is_empty());
    drop(r);
    until(
        "the upstream request is cancelled",
        || site.d.log(),
        async || (!site.e.records("disconnect").is_empty()).then_some(()),
    )
    .await;

    let kill = |rt: &FakeRt| {
        let pid = rt.records("argv").last().unwrap()["pid"].as_u64().unwrap();
        let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    };
    // the helper ends in the middle of its answer
    let mut r = site.ask("/v1/embeddings", "embed").send().await.unwrap();
    r.chunk().await.unwrap().unwrap();
    kill(&site.e);
    let rest = tokio::time::timeout(Duration::from_secs(10), r.chunk()).await;
    assert!(
        rest.expect("the cut stream hung").is_err(),
        "it looked complete"
    );

    // and before its answer starts
    let pending = tokio::spawn(site.ask("/v1/rerank", "rank").send());
    until(
        "the helper has the request",
        || site.d.log(),
        async || (!site.k.requests("/v1/rerank").is_empty()).then_some(()),
    )
    .await;
    kill(&site.k);
    let r = tokio::time::timeout(Duration::from_secs(10), pending).await;
    let (status, code, message) = error_of(r.expect("it hung").unwrap().unwrap()).await;
    // the answer of the chat route to a connection that fails before the headers
    assert_eq!(
        (status, code.as_str()),
        (502, "RUNTIME_UNHEALTHY"),
        "{message}"
    );
}
