#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.15: the tuner's daemon routes, through a real daemon, the real guard and
//! `fake-llama-server`. No test touches a GPU, a real runtime or a path outside its own
//! directory.
mod common;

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
        if !o.external {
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
