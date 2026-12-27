#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.1: `status` warns while `daemon.fallback_profile` is not marked stable (REQ-PROF-008/AC2).
//! Real daemon in external mode in front of the fake runtime; the real CLI.
mod common;

use common::runtime_rig::fake_bin;
use common::{DaemonProc, free_control_port};
use fake_llama_server::{Handle, ModelSpec, ModelsShape, Scenario};
use serde_json::{Value, json};
use std::time::Duration;

struct Rig {
    d: DaemonProc,
    upstream: Handle,
}

fn config(daemon: u16, upstream: &Handle, fallback: Option<&str>) -> String {
    let fallback = fallback.map_or(String::new(), |id| format!("fallback_profile = \"{id}\"\n"));
    let upstream = upstream.base_url().rsplit(':').next().unwrap().to_string();
    let profiles: String = ["A", "B"]
        .iter()
        .map(|id| format!("[profiles.{id}]\nruntime = \"rt\"\nmodel = \"/m/{id}.gguf\"\n"))
        .collect();
    format!(
        "schema_version = 2\n[daemon]\nport = {daemon}\nservice_name = \"lazyllama-test-none\"\n\
         runtime_process_mode = \"external\"\n{fallback}[upstream]\nport = {upstream}\n\
         [runtimes.rt]\ntype = \"llama.cpp\"\nserver = {:?}\n{profiles}",
        fake_bin().display().to_string()
    )
}

async fn rig(fallback: Option<&str>) -> Rig {
    let mut scenario = Scenario {
        models_shape: ModelsShape::Legacy,
        ..Scenario::default()
    };
    scenario.models.extend(["A", "B"].map(|id| ModelSpec {
        id: id.into(),
        loaded: false,
        never_loads: false,
    }));
    let upstream = fake_llama_server::spawn(scenario).await;
    let port = free_control_port();
    let d = DaemonProc::start_config(port, &config(port, &upstream, fallback), &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    Rig { d, upstream }
}

impl Rig {
    fn admin(&self) -> String {
        let path = self.d.runtime_dir().join("lazyllama/admin.token");
        std::fs::read_to_string(path).unwrap().trim().to_string()
    }

    async fn status(&self) -> Value {
        let res = reqwest::Client::new()
            .get(self.d.url("/v1/status"))
            .bearer_auth(self.admin())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{}", self.d.log());
        res.json().await.unwrap()
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_lazyllama"))
            .args(args)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", &self.d.run.0)
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}

const REASON: &str = "no validation workload has run on this profile; `runtime validate` does \
    not set this mark, and this version cannot set it yet, so no action is needed";

fn warning(profile: &str) -> Value {
    json!({
        "profile": profile,
        "stable": false,
        "reason": REASON,
    })
}

const LINE: &str = "warning:   fallback profile B is not marked stable (no validation \
    workload has run on this profile; `runtime validate` does not set this mark, and this \
    version cannot set it yet, so no action is needed)";

/// Verifies: REQ-PROF-008/AC2
#[tokio::test]
async fn status_and_the_cli_warn_about_a_fallback_profile_that_is_not_marked_stable() {
    let r = rig(Some("B")).await;
    assert_eq!(r.status().await["fallback_warning"], warning("B"));
    let text = r.cli(&["status"]);
    assert_eq!(text.lines().filter(|l| *l == LINE).count(), 1, "{text}");
}

/// Verifies: REQ-PROF-008/AC2
#[tokio::test]
async fn without_a_fallback_profile_there_is_no_warning() {
    let r = rig(None).await;
    let s = r.status().await;
    assert!(s.get("fallback_warning").is_none(), "{s}");
    let text = r.cli(&["status"]);
    assert!(!text.contains("fallback"), "{text}");
}

/// Verifies: REQ-PROF-008/AC2
///
/// A load that succeeds is no validation workload (INV-05): the warning stays.
#[tokio::test]
async fn a_successful_load_of_the_fallback_profile_keeps_the_warning() {
    let r = rig(Some("B")).await;
    let res = reqwest::Client::new()
        .post(r.d.url("/v1/chat/completions"))
        .bearer_auth(r.admin())
        .header("content-type", "application/json")
        .body(r#"{"model":"B","messages":[{"role":"user","content":"hi"}]}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", r.d.log());
    res.bytes().await.unwrap();
    assert_eq!(r.upstream.loaded(), ["B"]);
    let s = r.status().await;
    assert_eq!(s["resident"]["profile"], "B", "{s}");
    assert_eq!(s["fallback_warning"], warning("B"), "{s}");
}

/// Verifies: REQ-PROF-008/AC2
///
/// `daemon.fallback_profile` applies on a reload, so the warning follows it.
#[tokio::test]
async fn the_warning_follows_a_config_reload() {
    let r = rig(None).await;
    for (fallback, want) in [(Some("A"), warning("A")), (None, Value::Null)] {
        std::fs::write(
            r.d.config_path(),
            config(r.d.control_port, &r.upstream, fallback),
        )
        .unwrap();
        r.cli(&["config", "reload"]);
        assert_eq!(r.status().await["fallback_warning"], want);
    }
}
