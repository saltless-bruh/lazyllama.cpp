#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.12: the preserved endpoint behavior (REQ-MIG-007/AC1, AC2) through a daemon whose runtime
//! is started by the upstream backend `LlamaCpp`, from a v1 config and from a v2 config. The
//! runtime refuses to autoload, so a served chat proves that the daemon made the model resident.
mod common;

use common::runtime_rig::{cmdline, fake_bin, fake_nvidia_smi, live_with_marker};
use common::{DaemonProc, ShortDir, free_control_port};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Schema {
    V1,
    V2,
}

const SCENARIO: &str =
    "[[models]]\nid = \"A\"\n\n[[models]]\nid = \"B\"\n\n[[models]]\nid = \"BIG\"\n";
/// Profile id and estimated VRAM in GB; `BIG` cannot fit the fake 12 GB GPU.
const PROFILES: [(&str, f64); 3] = [("A", 1.0), ("B", 1.0), ("BIG", 1000.0)];

struct World {
    d: DaemonProc,
    server: PathBuf,
}

fn beside(server: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}.{suffix}", server.display()))
}

/// A private copy of the fake runtime; its sidecar files survive the hermetic runtime env.
fn fake_server(dir: &Path) -> PathBuf {
    let server = dir.join("fake-llama-server");
    std::fs::copy(fake_bin(), &server).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtimes/fake-a");
    for file in ["help.txt", "version.txt"] {
        std::fs::copy(fixtures.join(file), beside(&server, file)).unwrap();
    }
    std::fs::write(beside(&server, "scenario.toml"), SCENARIO).unwrap();
    std::fs::write(beside(&server, "record.jsonl"), "").unwrap();
    server
}

fn profiles(dir: &Path, runtime: &str) -> String {
    PROFILES
        .iter()
        .map(|(id, vram)| {
            let model = dir.join(format!("{id}.gguf"));
            std::fs::write(&model, [b"GGUF".as_slice(), &[0u8; 28]].concat()).unwrap();
            format!(
                "[profiles.{id}]\n{runtime}model = \"{}\"\nest_vram_gb = {vram:?}\nest_ram_gb = 0.1\n\n",
                model.display()
            )
        })
        .collect()
}

fn config(schema: Schema, dir: &Path, server: &Path, control: u16, upstream: u16) -> String {
    let server = server.display();
    match schema {
        Schema::V1 => {
            let ini = dir.join("router.ini");
            std::fs::write(&ini, "[A]\nmodel = a.gguf\n").unwrap();
            format!(
                "control_port = {control}\nport = {upstream}\n\
                 service_name = \"lazyllama-test-none\"\nllama_server = \"{server}\"\n\
                 router_ini = \"{}\"\nruntime_process_mode = \"managed\"\n\n{}",
                ini.display(),
                profiles(dir, "")
            )
        }
        Schema::V2 => format!(
            "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"r\"\n\n\
             [security]\nrequire_auth = false\n\n[upstream]\nport = {upstream}\n\n\
             [runtimes.r]\ntype = \"llama.cpp\"\nserver = \"{server}\"\n\n{}",
            profiles(dir, "runtime = \"r\"\n")
        ),
    }
}

async fn world(schema: Schema) -> World {
    let dir = ShortDir::new("par");
    let server = fake_server(&dir.0);
    let smi = fake_nvidia_smi(&[1000]);
    let path = format!(
        "{}:{}",
        smi.0.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let (control, upstream) = (free_control_port(), free_control_port());
    let text = config(schema, &dir.0, &server, control, upstream);
    let mut d = DaemonProc::start_config(control, &text, &[("PATH", &path)]);
    // removed when the daemon is dropped, after its processes have ended
    d.rig_dirs.extend([dir, smi]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    let w = World { d, server };
    w.ready().await;
    w.assert_started_by_the_backend();
    w
}

impl World {
    async fn status(&self) -> Value {
        reqwest::get(self.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn ready(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let s = self.status().await;
            if s["daemon_state"] == "READY" && s["runtime"]["health"] == "healthy" {
                return;
            }
            assert!(Instant::now() < end, "never ready: {s}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// `LlamaCpp` runs the runtime under this program's `runtime-guard`; nothing else does.
    fn assert_started_by_the_backend(&self) {
        let marker = self.server.display().to_string();
        let procs = live_with_marker(&marker);
        assert!(
            procs.iter().any(|p| {
                cmdline(p.pid).starts_with(&marker) && cmdline(p.ppid).contains(" runtime-guard ")
            }),
            "no runtime under a guard: {procs:?}\n{}",
            self.d.log()
        );
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(beside(&self.server, "record.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// The models of every `POST /models/load` the runtime received, in order.
    fn loads(&self) -> Vec<String> {
        self.records()
            .iter()
            .filter(|e| e["kind"] == "request" && e["path"] == "/models/load")
            .map(|e| {
                let body: Value = serde_json::from_str(e["body"].as_str().unwrap()).unwrap();
                body["model"].as_str().unwrap().to_string()
            })
            .collect()
    }

    async fn post(&self, path: &str, body: Value) -> (u16, String) {
        let r = reqwest::Client::new()
            .post(self.d.url(path))
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    async fn ensure(&self, profile: &str) -> (u16, Value) {
        let (code, text) = self.post("/v1/ensure", json!({ "profile": profile })).await;
        (code, serde_json::from_str(&text).unwrap())
    }
}

async fn chat_by_profile_name_makes_it_resident(schema: Schema) {
    let w = world(schema).await;
    for profile in ["A", "B"] {
        let marker = format!("parity-{profile}");
        let body = json!({"model": profile, "stream": true,
            "messages": [{"role": "user", "content": marker}]});
        let (code, text) = w.post("/v1/chat/completions", body).await;
        assert_eq!(code, 200, "{text}\n{}", w.d.log());
        assert!(text.contains("[DONE]"), "{text}");
        // resident before serving: the load of this model came before the client's request
        let records = w.records();
        let load = records.iter().position(|e| {
            e["path"] == "/models/load" && e["body"].as_str().unwrap().contains(profile)
        });
        let served = records.iter().rposition(|e| {
            e["path"] == "/v1/chat/completions"
                && e["body"].as_str().is_some_and(|b| b.contains(&marker))
        });
        assert!(
            load.is_some() && load < served,
            "load {load:?}, chat {served:?}"
        );
    }
    assert_eq!(w.loads(), ["A", "B"]);
}

async fn ensure_reports_loaded_resident_or_a_rejection(schema: Schema) {
    let w = world(schema).await;
    let (code, v) = w.ensure("A").await;
    assert_eq!((code, v["status"].as_str()), (200, Some("loaded")), "{v}");
    assert_eq!(v["model"], "A", "{v}");
    let (code, v) = w.ensure("A").await;
    assert_eq!(
        (code, v["status"].as_str()),
        (200, Some("already_resident")),
        "{v}"
    );
    let (code, v) = w.ensure("BIG").await;
    assert_eq!(v["error"]["code"], "ORACLE_REJECTED", "{code} {v}");
    assert!(code >= 400, "{code} {v}");
    let (code, v) = w.ensure("NOPE").await;
    assert_eq!(code, 404, "{v}");
    assert_eq!(v["error"]["code"], "MODEL_NOT_FOUND", "{v}");
    assert_eq!(w.loads(), ["A"], "one load, none for a rejected profile");
}

/// The only RT-014 evidence a single test gives: the hot-swap by model id, a P0-P3 behavior,
/// holds with a v1 config on backend 1. It does not show that every P0-P3 characterization and
/// protocol test passes through that backend; the T4.12 run record does (PROGRESS.md).
///
/// Verifies: REQ-MIG-007/AC1, REQ-RT-014/AC1
#[tokio::test]
async fn v1_chat_by_profile_name_makes_it_resident_through_llama_cpp() {
    chat_by_profile_name_makes_it_resident(Schema::V1).await;
}

/// Verifies: REQ-MIG-007/AC1
#[tokio::test]
async fn v2_chat_by_profile_name_makes_it_resident_through_llama_cpp() {
    chat_by_profile_name_makes_it_resident(Schema::V2).await;
}

/// Verifies: REQ-MIG-007/AC2
#[tokio::test]
async fn v1_ensure_reports_loaded_resident_or_a_rejection_through_llama_cpp() {
    ensure_reports_loaded_resident_or_a_rejection(Schema::V1).await;
}

/// Verifies: REQ-MIG-007/AC2
#[tokio::test]
async fn v2_ensure_reports_loaded_resident_or_a_rejection_through_llama_cpp() {
    ensure_reports_loaded_resident_or_a_rejection(Schema::V2).await;
}
