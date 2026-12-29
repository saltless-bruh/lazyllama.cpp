#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.15: the tuner's daemon routes, through a real daemon, the real guard and
//! `fake-llama-server`. No test touches a GPU, a real runtime or a path outside its own
//! directory.
mod common;
#[path = "tuner_apply/pending.rs"]
mod pending;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::{fake_bin, fake_nvidia_smi, start_managed};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Flags that the tuner's controls need and the `fake-a` help does not list.
const MORE_HELP: &str = "
----- tuner params -----

-fa,   --flash-attn [on|off|auto]       set Flash Attention use (default: 'auto')
-ctk,  --cache-type-k TYPE              KV cache data type for K
                                        allowed values: f32, f16, q8_0, q4_0
-ctv,  --cache-type-v TYPE              KV cache data type for V
                                        allowed values: f32, f16, q8_0, q4_0
       --mlock                          force system to keep model in RAM
-np,   --parallel N                     number of parallel sequences
       --no-jinja                       do not use the jinja templates
       --context-shift                  use context shift
-cb,   --cont-batching                  enable continuous batching
";

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes")
        .join(rel)
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

struct World {
    d: DaemonProc,
    dir: ShortDir,
    up: u16,
    _smi: ShortDir,
}

#[derive(Default)]
struct Opts<'a> {
    /// Top-level keys of the fake's scenario.
    scenario: &'a str,
    external: bool,
    /// A runtime with no router: the help lists no preset option.
    single: bool,
    /// Every `nvidia-smi` query takes this long, so the oracle check is slow.
    slow_oracle_ms: u64,
    /// Config text appended at the end.
    extra: &'a str,
}

impl World {
    async fn new(o: Opts<'_>) -> World {
        let dir = ShortDir::new("tu");
        let root = dir.0.clone();
        let server = root.join("llama-server");
        std::fs::copy(fake_bin(), &server).unwrap();
        std::fs::create_dir_all(root.join("m")).unwrap();
        for m in ["a", "b", "f"] {
            std::fs::write(root.join(format!("m/{m}.gguf")), b"GGUF").unwrap();
        }
        let scenario = root.join("scenario.toml");
        std::fs::write(
            &scenario,
            format!(
                "async_unload = true\n{}\n[[models]]\nid = \"A\"\n\n[[models]]\nid = \"B\"\n\n\
                 [[models]]\nid = \"F\"\n",
                o.scenario
            ),
        )
        .unwrap();
        let help = root.join("help.txt");
        let text = std::fs::read_to_string(fixture("fake-a/help.txt")).unwrap();
        let text: String = text
            .lines()
            .filter(|l| !o.single || !l.contains("--models-preset") && !l.contains("--models-max"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&help, text + MORE_HELP).unwrap();
        let record = root.join("record.jsonl");
        std::fs::write(&record, "").unwrap();
        let (control, up) = (free_port(), free_port());
        let mode = if o.external {
            "runtime_process_mode = \"external\"\n"
        } else {
            ""
        };
        let cfg = format!(
            "# operator notes\nschema_version = 2\n\n[daemon]\nport = {control}\n\
             default_runtime = \"main\"\n{mode}\n[security]\nrequire_auth = false\n\n\
             [upstream]\nport = {up}\n\n[storage]\ndata_dir = {data}\n\n\
             [runtimes.main]\ntype = \"llama.cpp\"\nserver = {s}\n\
             env = {{ FAKE_SCENARIO = {sc}, FAKE_RECORD = {rec}, FAKE_HELP_FIXTURE = {h}, FAKE_VERSION_FIXTURE = {v} }}\n\n\
             # the first one\n[profiles.A]\nruntime = \"main\"\nmodel = {a} # the file\n\
             ctx_size = 4096 # room\nest_vram_gb = 1.0\nest_ram_gb = 1.0\n\n\
             [profiles.B]\nruntime = \"main\"\nmodel = {b}\nctx_size   =   2048   # b room\n\
             est_vram_gb = 1.0\nest_ram_gb = 1.0\n\n{extra}",
            data = q(&root.join("data")),
            s = q(&server),
            sc = q(&scenario),
            rec = q(&record),
            h = q(&help),
            v = q(&fixture("fake-a/version.txt")),
            a = q(&root.join("m/a.gguf")),
            b = q(&root.join("m/b.gguf")),
            extra = o.extra,
        );
        let smi = fake_nvidia_smi(&[1000]);
        if o.slow_oracle_ms > 0 {
            let script = smi.0.join("nvidia-smi");
            let body = std::fs::read_to_string(&script).unwrap();
            let slow = format!("#!/bin/sh\nsleep {}\n", o.slow_oracle_ms as f64 / 1000.0);
            std::fs::write(&script, body.replacen("#!/bin/sh\n", &slow, 1)).unwrap();
        }
        let path = format!(
            "{}:{}",
            smi.0.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let state = root.join("state").display().to_string();
        let d = DaemonProc::start_config(
            control,
            &cfg,
            &[("PATH", &path), ("XDG_STATE_HOME", &state)],
        );
        let w = World {
            d,
            dir,
            up,
            _smi: smi,
        };
        std::fs::set_permissions(w.d.config_path(), std::fs::Permissions::from_mode(0o640))
            .unwrap();
        assert_eq!(w.d.wait_healthz(Duration::from_secs(10)).await, 200);
        if !o.external && !o.single {
            w.wait_runtime().await;
        }
        w
    }

    /// Until the runtime answered a health probe: only then does it take requests.
    async fn wait_runtime(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let (_, v) = self.get("/admin/runtimes").await;
            if v["health"] == "healthy" {
                return;
            }
            assert!(Instant::now() < end, "never healthy: {v}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn token(&self) -> String {
        std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token"))
            .unwrap()
            .trim()
            .to_string()
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let r = reqwest::Client::new()
            .get(self.d.url(path))
            .bearer_auth(self.token())
            .send()
            .await
            .unwrap();
        let code = r.status().as_u16();
        (code, r.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        post(&self.d, &self.token(), path, body).await
    }

    async fn params(&self, id: &str, params: Value) -> (u16, Value) {
        self.post(
            &format!("/admin/profile/{id}/params"),
            json!({ "params": params }),
        )
        .await
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.d.config_path()).unwrap()
    }

    /// The model listing of the fake runtime, asked with this test's own runtime key.
    async fn preset(&self, id: &str) -> (String, String) {
        let key =
            std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/runtime.key")).unwrap();
        let v: Value = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{}/models", self.up))
            .bearer_auth(key.trim())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let m = v["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("no model {id}: {v}"));
        (
            m["status"]["value"].as_str().unwrap().to_string(),
            m["status"]["preset"].as_str().unwrap().to_string(),
        )
    }

    async fn apply(&self, id: &str) {
        let (code, v) = self
            .post("/admin/profile/apply", json!({ "profile": id }))
            .await;
        assert_eq!(code, 200, "{v}\n{}", self.d.log());
    }

    /// The runtime process tree's starts, as the fake recorded them.
    fn starts(&self) -> usize {
        std::fs::read_to_string(self.dir.0.join("record.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("\"kind\":\"argv\""))
            .count()
    }
}

async fn post(d: &DaemonProc, token: &str, path: &str, body: Value) -> (u16, Value) {
    let r = reqwest::Client::new()
        .post(d.url(path))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(Value::Null))
}

/// Verifies: REQ-TUI-004/AC3, REQ-CFG-012/AC1, REQ-CFG-012/AC2, REQ-PROF-003/AC1
#[tokio::test]
async fn controls_show_scope_and_apply_writes_profile() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let (before, starts) = (w.config(), w.starts());

    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(v["applied"], true, "{v}");
    assert_eq!(v["change"], "reload_model", "{v}");
    assert_eq!(v["scope"], "model_reload", "{v}");
    assert_eq!(
        w.config(),
        before.replace("ctx_size = 4096 # room", "ctx_size = 8192 # room")
    );
    let backup = PathBuf::from(v["backup"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), before);
    for p in [w.d.config_path(), backup] {
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "{}", p.display());
    }
    let (state, preset) = w.preset("A").await;
    assert_eq!(state, "loaded", "{preset}");
    assert!(preset.contains("ctx-size = 8192"), "{preset}");
    assert_eq!(w.starts(), starts, "a model-scope value restarts nothing");
}

/// Verifies: REQ-TUI-004/AC3, REQ-PROF-003/AC1
#[tokio::test]
async fn a_profile_that_is_not_resident_takes_effect_at_its_next_load() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let (before, starts, a) = (w.config(), w.starts(), w.preset("A").await);

    let (code, v) = w.params("B", json!({ "ctx_size": 6144 })).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["written"], true, "{v}");
    assert_eq!(v["applied"], false, "{v}");
    assert_eq!(v["change"], "none", "{v}");
    assert!(
        v["statement"].as_str().unwrap().contains("next load"),
        "{v}"
    );
    assert_eq!(
        w.config(),
        before.replace(
            "ctx_size   =   2048   # b room",
            "ctx_size   =   6144   # b room"
        )
    );
    assert_eq!(w.preset("A").await, a, "the resident model is not touched");
    assert_eq!(w.starts(), starts);

    // the next load is a client's request for B: the router holds the new value for it
    let r = reqwest::Client::new()
        .post(w.d.url("/v1/chat/completions"))
        .json(&json!({ "model": "B", "messages": [{ "role": "user", "content": "x" }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", w.d.log());
    let _ = r.bytes().await;
    let (state, preset) = w.preset("B").await;
    assert_eq!(state, "loaded", "{preset}");
    assert!(preset.contains("ctx-size = 6144"), "{preset}");
}

/// Verifies: REQ-TUI-004/AC3
#[tokio::test]
async fn dry_run_says_what_would_happen_and_writes_nothing() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let before = w.config();
    for (id, change) in [("A", "reload_model"), ("B", "none")] {
        let (code, v) = w
            .post(
                &format!("/admin/profile/{id}/params"),
                json!({ "params": { "ctx_size": 8192 }, "dry_run": true }),
            )
            .await;
        assert_eq!(code, 200, "{v}");
        assert_eq!(v["dry_run"], true, "{v}");
        assert_eq!(v["written"], false, "{v}");
        assert_eq!(v["change"], change, "{v}");
        assert_eq!(v["scope"], "model_reload", "{v}");
        assert!(v["statement"].is_string(), "{v}");
        assert_eq!(v["active"], 0, "{v}");
        assert_eq!(v["queued"], 0, "{v}");
    }
    assert_eq!(w.config(), before);
    assert!(!w.d.config_path().with_extension("toml.bak").exists());
}

/// Verifies: REQ-TUI-004/AC2, REQ-PROF-005/AC1
#[tokio::test]
async fn a_refused_change_writes_nothing() {
    let w = World::new(Opts {
        extra: "[profiles.F]\nruntime = \"main\"\nmodel = \"/nope/huge.gguf\"\nest_vram_gb = 100.0\nest_ram_gb = 1.0\n",
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    let before = w.config();
    for (id, params, code, needle) in [
        (
            "A",
            json!({ "warp_speed": 1 }),
            "CONFIG_INVALID",
            "warp_speed",
        ),
        (
            "A",
            json!({ "warp_speed": null }),
            "CONFIG_INVALID",
            "warp_speed",
        ),
        (
            "A",
            json!({ "ctx_size": "big" }),
            "CONFIG_INVALID",
            "ctx_size",
        ),
        ("A", json!({ "ctx_size": -5 }), "CONFIG_INVALID", "ctx_size"),
        (
            "A",
            json!({ "n_cpu_moe": 4, "jinja": true, "rope_freq_base": 1.5 }),
            "RUNTIME_CAPABILITY_MISSING",
            "rope_freq_base",
        ),
        ("Z", json!({ "ctx_size": 1024 }), "MODEL_NOT_FOUND", "Z"),
        ("F", json!({ "ctx_size": 1024 }), "ORACLE_REJECTED", "F"),
    ] {
        let (status, v) = w.params(id, params.clone()).await;
        assert!(status >= 400, "{params}: {v}");
        assert_eq!(v["error"]["code"], code, "{params}: {v}");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(message.contains(needle), "{params}: {message}");
    }
    assert_eq!(w.config(), before);
}

/// Verifies: REQ-TUI-004/AC3, REQ-ERR-005/AC1
#[tokio::test]
async fn a_written_change_that_cannot_be_applied_is_never_reported_as_success() {
    let w = World::new(Opts {
        scenario: "ignore_reload = true",
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    let before = w.config();
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert!(code >= 400, "{v}");
    let e = &v["error"];
    assert_eq!(e["details"]["written"], true, "{v}");
    assert_eq!(e["details"]["applied"], false, "{v}");
    let backup = e["details"]["backup"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(backup).unwrap(), before);
    let message = e["message"].as_str().unwrap();
    assert!(
        message.contains("NOT applied") && message.contains(backup) && message.contains("preset"),
        "{message}"
    );
    // asking again is not "nothing changes": the running model still has the old value
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert!(code >= 400, "{v}");
    assert_eq!(v["error"]["details"]["written"], false, "{v}");
    assert_eq!(v["error"]["details"]["applied"], false, "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("NOT applied"), "{message}");
    assert!(w.config().contains("ctx_size = 8192 # room"));
    let log = w.d.log();
    assert!(
        log.contains("TUNER ERROR: the profile was written to"),
        "{log}"
    );
}

/// Verifies: REQ-CFG-012/AC1, REQ-CFG-012/AC2
#[tokio::test]
async fn a_profile_file_is_edited_where_it_is_defined() {
    let w = World::new(Opts::default()).await;
    let dir = w.d.config_path().parent().unwrap().join("profiles");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("F.toml");
    let text = format!(
        "# file profile\r\nruntime = \"main\"\r\nmodel = {m} # gguf\r\nctx_size = 1024 # small\r\nbatch = 64\r\n",
        m = q(&w.dir.0.join("m/f.gguf"))
    );
    std::fs::write(&file, &text).unwrap();
    let (code, v) = w.post("/admin/config/reload", json!({})).await;
    assert_eq!(code, 200, "{v}");
    let before = w.config();
    let (code, v) = w
        .params(
            "F",
            json!({ "ctx_size": 2048, "batch": null, "mlock": true }),
        )
        .await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["file"], file.display().to_string(), "{v}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        text.replace("ctx_size = 1024", "ctx_size = 2048")
            .replace("batch = 64\r\n", "mlock = true\r\n")
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("F.toml.bak")).unwrap(),
        text
    );
    assert_eq!(w.config(), before);
}

/// Verifies: REQ-TUI-004/AC2, REQ-TUI-004/AC3, REQ-TUI-004/AC4
#[tokio::test]
async fn the_tuner_view_carries_values_reasons_choices_and_scope() {
    let w = World::new(Opts::default()).await;
    let (code, v) = w.get("/admin/tuner?profile=A").await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["profile"], "A");
    assert_eq!(v["read_only"], Value::Null);
    let control = |name: &str| {
        v["controls"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["param"] == name)
            .unwrap_or_else(|| panic!("no control {name}: {v}"))
            .clone()
    };
    assert_eq!(control("ctx_size")["value"], 4096);
    assert_eq!(control("ctx_size")["scope"], "model_reload");
    assert_eq!(control("ctx_size")["enabled"], true);
    assert_eq!(control("batch")["value"], Value::Null);
    assert_eq!(
        control("cache_type_k")["choices"],
        json!(["f32", "f16", "q8_0", "q4_0"])
    );
    assert_eq!(
        control("flash_attention")["choices"],
        json!(["on", "off", "auto"])
    );
    let draft = control("draft_model");
    assert_eq!(draft["enabled"], false);
    assert!(
        draft["reason"].as_str().unwrap().contains("draft_model"),
        "{draft}"
    );
    let rope = control("rope_freq_base");
    assert!(
        rope["reason"]
            .as_str()
            .unwrap()
            .contains("--rope-freq-base"),
        "{rope}"
    );
    assert_eq!(control("override_tensor")["enabled"], false);
    for absent in [
        "n_cpu_moe",
        "host_register",
        "async_cpu",
        "moe_cache_capacity",
        "expert_prefetch",
    ] {
        assert!(
            !v["controls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["param"] == absent),
            "{absent} belongs to the MoE page (P8)"
        );
    }
    // an unknown or absent profile falls back to the first one
    let (_, v) = w.get("/admin/tuner?profile=None").await;
    assert_eq!(v["profile"], "A", "{v}");
    assert_eq!(v["profiles"], json!(["A", "B"]));
}

/// Verifies: REQ-TUI-003/AC1
#[tokio::test]
async fn the_models_and_runtimes_routes_carry_what_f2_and_f3_show() {
    let w = World::new(Opts {
        extra: "[profiles.F]\nruntime = \"main\"\nmodel = \"/nope/x.gguf\"\n",
        ..Opts::default()
    })
    .await;
    let (code, v) = w.get("/admin/models").await;
    assert_eq!(code, 200, "{v}");
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    assert_eq!(rows[0]["id"], "A");
    assert_eq!(rows[0]["available"], true, "{v}");
    assert_eq!(rows[0]["oracle"]["ok"], true, "{v}");
    assert_eq!(rows[2]["available"], false, "{v}");
    assert!(
        rows[2]["reason"].as_str().unwrap().contains("/nope/x.gguf"),
        "{v}"
    );

    let (code, v) = w.get("/admin/runtimes").await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["health"], "healthy", "{v}");
    let row = &v["runtimes"][0];
    assert!(row["fingerprint"].get("cuda_version").is_some(), "{v}");
    assert!(row["fingerprint"]["cuda_source"].is_string(), "{v}");
}

/// Verifies: REQ-TUI-004/AC3
#[tokio::test]
async fn v1_config_makes_tuner_read_only_with_message() {
    let m = start_managed("", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let ini = std::fs::read_to_string(&m.marker).unwrap();
    let config = std::fs::read_to_string(m.d.config_path()).unwrap();
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .get(m.d.url("/admin/tuner?profile=A"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    let v: Value = r.json().await.unwrap();
    assert!(
        v["read_only"]
            .as_str()
            .unwrap()
            .contains("run `lazyllama config migrate` first"),
        "{v}"
    );
    let (code, v) = post(
        &m.d,
        token.trim(),
        "/admin/profile/A/params",
        json!({ "params": { "ctx_size": 4096 } }),
    )
    .await;
    assert!(code >= 400, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("config migrate"),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(&m.marker).unwrap(), ini);
    assert_eq!(std::fs::read_to_string(m.d.config_path()).unwrap(), config);
}

/// Verifies: REQ-TUI-004/AC3, REQ-RT-019/AC1
#[tokio::test]
async fn external_mode_makes_the_tuner_read_only() {
    let w = World::new(Opts {
        external: true,
        ..Opts::default()
    })
    .await;
    let before = w.config();
    let (code, v) = w.get("/admin/tuner?profile=A").await;
    assert_eq!(code, 200, "{v}");
    let why = v["read_only"].as_str().unwrap();
    assert!(why.contains("external mode"), "{why}");
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert!(code >= 400, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("external mode"),
        "{v}"
    );
    assert_eq!(w.config(), before);
}

/// Verifies: REQ-PROF-006/AC1, REQ-PROF-006/AC2
#[tokio::test]
async fn derive_baseline_lists_what_it_could_not_express() {
    let w = World::new(Opts {
        extra: "[runtimes.moe]\ntype = \"llama.cpp\"\nserver = \"/nope/llama-server\"\n",
        ..Opts::default()
    })
    .await;
    let (code, v) = w
        .post(
            "/admin/profile/derive-baseline",
            json!({ "profile": "A", "as": "A-base" }),
        )
        .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["not_expressed"], json!([]), "{v}");
}

/// Verifies: REQ-TUI-004/AC3
#[tokio::test]
async fn an_unchanged_file_is_still_applied_to_the_resident_model() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    // the file is edited by hand and not reloaded: the running model has the old value
    let edited = w.config().replace("ctx_size = 4096", "ctx_size = 8192");
    std::fs::write(w.d.config_path(), &edited).unwrap();
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["written"], false, "{v}");
    assert_eq!(v["applied"], true, "{v}");
    assert_eq!(v["change"], "reload_model", "{v}");
    let (_, preset) = w.preset("A").await;
    assert!(preset.contains("ctx-size = 8192"), "{preset}");
    // and once the running model has them, nothing is due
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["change"], "none", "{v}");
    assert_eq!(w.config(), edited);
}

/// Verifies: REQ-PROF-003/AC2, REQ-TUI-004/AC3
#[tokio::test]
async fn a_runtime_without_a_router_reports_a_restart() {
    let w = World::new(Opts {
        single: true,
        ..Opts::default()
    })
    .await;
    let (code, v) = w.get("/admin/tuner?profile=A").await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    for c in v["controls"].as_array().unwrap() {
        assert_eq!(c["scope"], "runtime_restart", "{c}");
    }
    w.apply("A").await;
    w.wait_runtime().await;
    let starts = w.starts();
    let (code, v) = w
        .post(
            "/admin/profile/A/params",
            json!({ "params": { "ctx_size": 8192 }, "dry_run": true }),
        )
        .await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["scope"], "runtime_restart", "{v}");
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert_eq!(code, 200, "{v}\n{}", w.d.log());
    assert_eq!(v["change"], "restart_process", "{v}");
    assert_eq!(v["scope"], "runtime_restart", "{v}");
    assert!(w.starts() > starts);
}

/// A `false` that writes no flag would change nothing, so it is not accepted as a setting.
///
/// Verifies: REQ-TUI-004/AC2, INV-18
#[tokio::test]
async fn a_false_that_writes_no_flag_is_refused() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let before = w.config();
    let (code, v) = w.params("A", json!({ "mlock": false })).await;
    assert!(code >= 400, "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(message.contains("writes no flag"), "{message}");
    assert_eq!(w.config(), before);

    let (_, v) = w.get("/admin/tuner?profile=A").await;
    let note = |name: &str| {
        v["controls"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["param"] == name)
            .unwrap()["note"]
            .clone()
    };
    // whether the help lists an off spelling (--no-jinja) or not, the tuner cannot write it
    for name in ["jinja", "ctx_shift", "cont_batching"] {
        assert_eq!(
            note(name),
            "default can mean on; the tuner cannot turn it off",
            "{name}: {v}"
        );
    }
    assert_eq!(note("mlock"), Value::Null);
}

/// The preflight of `profile apply` covers every profile of the env group.
///
/// Verifies: REQ-TUI-004/AC3, REQ-PROF-005/AC1
#[tokio::test]
async fn an_invalid_sibling_profile_is_refused_before_the_write() {
    let w = World::new(Opts::default()).await;
    w.apply("A").await;
    let sibling = format!(
        "{}[profiles.S]\nruntime = \"main\"\nmodel = {}\nrope_freq_base = 1.0\n",
        w.config(),
        q(&w.dir.0.join("m/f.gguf"))
    );
    std::fs::write(w.d.config_path(), &sibling).unwrap();
    let (code, v) = w.post("/admin/config/reload", json!({})).await;
    assert_eq!(code, 200, "{v}");
    for dry_run in [true, false] {
        let (code, v) = w
            .post(
                "/admin/profile/A/params",
                json!({ "params": { "ctx_size": 8192 }, "dry_run": dry_run }),
            )
            .await;
        assert!(code >= 400, "dry_run {dry_run}: {v}");
        assert_eq!(v["error"]["code"], "RUNTIME_CAPABILITY_MISSING", "{v}");
    }
    assert_eq!(w.config(), sibling);
}

/// Verifies: REQ-TUI-004/AC3, REQ-ERR-005/AC1
#[tokio::test]
async fn a_client_that_leaves_does_not_cut_the_change_short() {
    let w = World::new(Opts {
        slow_oracle_ms: 700,
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    let gone = reqwest::Client::new()
        .post(w.d.url("/admin/profile/A/params"))
        .bearer_auth(w.token())
        .json(&json!({ "params": { "ctx_size": 8192 } }))
        .timeout(Duration::from_millis(200))
        .send()
        .await;
    assert!(gone.is_err(), "the client was to give up first");
    let end = Instant::now() + Duration::from_secs(20);
    while !w.d.log().contains(">>> TUNER: A: ") {
        assert!(Instant::now() < end, "never finished:\n{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(w.config().contains("ctx_size = 8192 # room"));
    let (_, preset) = w.preset("A").await;
    assert!(preset.contains("ctx-size = 8192"), "{preset}");
}

/// Verifies: INV-18, REQ-TUI-004/AC3
#[tokio::test]
async fn an_unreadable_config_is_not_called_a_v1_config() {
    let w = World::new(Opts::default()).await;
    let path = w.d.config_path();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let (code, v) = w.get("/admin/tuner?profile=A").await;
    assert_eq!(code, 200, "{v}");
    let why = v["read_only"].as_str().unwrap();
    assert!(why.contains("cannot read"), "{why}");
}

/// The TUI's own calls, made by `dispatch` against a real daemon.
///
/// Verifies: REQ-TUI-001/AC1, REQ-TUI-004/AC3, REQ-PROF-006/AC1
#[tokio::test(flavor = "multi_thread")]
async fn dispatch_sends_the_tuner_actions_and_brings_the_answers_back() {
    use lazyllama::events::{Event, ViewReply};
    use lazyllama::tui::action::{Action, Fetch};
    use lazyllama::tui::dispatch::{DispatchCtx, dispatch};
    let w = World::new(Opts::default()).await;
    let run = w.d.runtime_dir().join("lazyllama");
    let paths = lazyllama::daemon::paths::RuntimePaths {
        socket: run.join("lazyllama.sock"),
        token: run.join("admin.token"),
        lock: run.join("daemon.lock"),
        dir: run,
    };
    let (client, _) = lazyllama::client::connect(Some(&paths), 1).await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let ctx = DispatchCtx {
        tx,
        client: std::sync::Arc::new(std::sync::RwLock::new(Some(client))),
    };
    let mut app = lazyllama::tui::state::App::default();
    let mut answer = async |action| {
        dispatch(action, &mut app, &ctx);
        let got = tokio::time::timeout(Duration::from_secs(20), rx.recv()).await;
        match got.unwrap().unwrap() {
            Event::View(reply) => *reply,
            _ => panic!("expected a view reply"),
        }
    };
    match answer(Action::Fetch(Fetch::Tuner(Some("B".into())))).await {
        ViewReply::Tuner { asked, result } => {
            assert_eq!(asked.as_deref(), Some("B"));
            assert_eq!(result.unwrap()["profile"], "B");
        }
        other => panic!("{other:?}"),
    }
    let params = std::collections::BTreeMap::from([("ctx_size".to_string(), Some(json!(3072)))]);
    let apply = Action::ApplyTuner {
        profile: "B".into(),
        params: params.clone(),
        resident: Some(false),
        restart: false,
    };
    match answer(apply).await {
        ViewReply::Applied {
            profile,
            sent,
            result,
        } => {
            assert_eq!((profile.as_str(), sent), ("B", params));
            assert_eq!(result.unwrap()["written"], true);
        }
        other => panic!("{other:?}"),
    }
    assert!(w.config().contains("ctx_size   =   3072   # b room"));
    let derive = Action::DeriveBaseline {
        profile: "B".into(),
        new_id: "B-base".into(),
    };
    match answer(derive).await {
        ViewReply::Derived(result) => assert_eq!(result.unwrap()["derived"], "B-base"),
        other => panic!("{other:?}"),
    }
}

/// Why the note of these switches says that the tuner cannot turn them off: the off spelling is
/// rejected in `extra_args` too. When the config accepts it, the note has to change.
///
/// Verifies: REQ-TUI-004/AC2, REQ-PROF-001/AC1
#[tokio::test]
async fn the_config_rejects_the_off_spellings_in_extra_args() {
    let w = World::new(Opts::default()).await;
    let good = w.config();
    for (flag, param) in [
        ("--no-jinja", "jinja"),
        ("--no-cont-batching", "cont_batching"),
        ("--no-context-shift", "ctx_shift"),
    ] {
        let bad = good.replace(
            "[profiles.A]\n",
            &format!("[profiles.A]\nextra_args = [\"{flag}\"]\n"),
        );
        assert_ne!(bad, good);
        std::fs::write(w.d.config_path(), bad).unwrap();
        let (code, v) = w.post("/admin/config/reload", json!({})).await;
        assert!(code >= 400, "{flag}: {v}");
        let message = v["error"]["message"].as_str().unwrap();
        assert!(message.contains(&format!("`{param}`")), "{flag}: {message}");
    }
}

/// An env param moves the profile to another env group: that group is the one that has to
/// start, so its profiles are the ones checked.
///
/// Verifies: REQ-TUI-004/AC3, REQ-PROF-005/AC1
#[tokio::test]
async fn the_preflight_checks_the_env_group_the_change_leads_to() {
    let w = World::new(Opts {
        extra: "[runtimes.main.capability_overrides]\nhost_register_env = true\n\n\
                [profiles.S]\nruntime = \"main\"\nmodel = \"/nope/s.gguf\"\n\
                host_register = true\nrope_freq_base = 1.0\n",
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    let before = w.config();
    let (code, v) = w.params("A", json!({ "host_register": true })).await;
    assert!(code >= 400, "{v}");
    assert_eq!(v["error"]["code"], "RUNTIME_CAPABILITY_MISSING", "{v}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("\"S\""),
        "{v}"
    );
    assert_eq!(w.config(), before);
}

/// Verifies: REQ-TUI-004/AC3, REQ-ERR-005/AC1
#[tokio::test]
async fn a_failed_reload_after_the_write_is_logged_with_the_backup() {
    let keys = ShortDir::new("tk");
    let key = keys.0.join("key");
    std::fs::write(&key, "test-only-key\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let extra = format!(
        "[[security.keys]]\nlabel = \"t\"\nscope = \"inference\"\nfile = {}\n",
        q(&key)
    );
    let w = World::new(Opts {
        extra: &extra,
        ..Opts::default()
    })
    .await;
    w.apply("A").await;
    // the edit is valid, but the reload cannot read the key file any more
    std::fs::remove_file(&key).unwrap();
    let (code, v) = w.params("A", json!({ "ctx_size": 8192 })).await;
    assert!(code >= 400, "{v}");
    assert_eq!(v["error"]["details"]["written"], true, "{v}");
    let backup = v["error"]["details"]["backup"].as_str().unwrap();
    let log = w.d.log();
    let line = log
        .lines()
        .find(|l| l.contains(">>> TUNER ERROR"))
        .unwrap_or_else(|| panic!("no tuner error line:\n{log}"));
    for part in ["written", "NOT applied", backup] {
        assert!(line.contains(part), "{part}: {line}");
    }
}

/// Verifies: REQ-SEC-003/AC3, REQ-PROF-006/AC1
///
/// No writer of a profile writes into, or from, a file that holds a literal secret.
#[tokio::test]
async fn no_profile_writer_takes_a_file_with_a_literal_secret() {
    let w = World::new(Opts::default()).await;
    let edited = format!(
        "{}\n[profiles.S]\nruntime = \"main\"\nmodel = \"/nope/s.gguf\"\nprocess_env = {{ HF_TOKEN = \"hf_PLANTED\" }}\n",
        w.config()
    );
    std::fs::write(w.d.config_path(), &edited).unwrap();
    for (path, body) in [
        (
            "/admin/profile/A/params",
            json!({ "params": { "ctx_size": 2048 } }),
        ),
        (
            "/admin/profile/derive-baseline",
            json!({ "profile": "A", "as": "A-base" }),
        ),
    ] {
        let (code, v) = w.post(path, body).await;
        assert!(code >= 400, "{path}: {v}");
        assert!(!v.to_string().contains("hf_PLANTED"), "{v}");
        assert!(v.to_string().contains("HF_TOKEN"), "{v}");
        assert_eq!(w.config(), edited, "{path}");
    }
}

/// Verifies: REQ-SEC-003/AC3, REQ-RT-013/AC2
///
/// The promotion writer reads through the same check.
#[tokio::test]
async fn a_promotion_takes_no_file_with_a_literal_secret() {
    let w = World::new(Opts {
        extra: "[runtimes.cand]\ntype = \"llama.cpp\"\nserver = \"/nope/llama-server\"\n",
        ..Opts::default()
    })
    .await;
    let edited = format!(
        "{}\n[profiles.S]\nruntime = \"main\"\nmodel = \"/nope/s.gguf\"\nprocess_env = {{ HF_TOKEN = \"hf_PLANTED\" }}\n",
        w.config()
    );
    std::fs::write(w.d.config_path(), &edited).unwrap();
    let body = json!({ "candidate": "cand", "target": "main" });
    let (code, v) = w.post("/admin/runtime/promote", body).await;
    assert!(code >= 400, "{v}");
    assert!(!v.to_string().contains("hf_PLANTED"), "{v}");
    assert!(v.to_string().contains("HF_TOKEN"), "{v}");
    assert_eq!(w.config(), edited);
}

/// Verifies: REQ-SEC-003/AC3, REQ-PROF-006/AC1
///
/// The writer of a derived profile judges a name as the loader does.
#[tokio::test]
async fn a_profile_that_the_loader_takes_can_be_derived() {
    let w = World::new(Opts {
        extra: "[profiles.T]\nruntime = \"main\"\nmodel = \"/nope/t.gguf\"\nctx_size = 1024\nprocess_env = { TIKTOKEN_CACHE_DIR = \"/x\" }\n",
        ..Opts::default()
    })
    .await;
    let body = json!({ "profile": "T", "as": "T-base" });
    let (code, v) = w.post("/admin/profile/derive-baseline", body).await;
    assert_eq!(code, 200, "{v}");
}
