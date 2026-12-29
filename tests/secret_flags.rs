#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! A credential option is a secret under every spelling of it (REQ-SEC-006): `-hft` is
//! `--hf-token`. A real daemon and CLI against `fake-llama-server` with the captured help of
//! the upstream build.
mod common;

use common::daemon_proc::{DaemonProc, ShortDir, free_port};
use common::runtime_rig::fake_bin;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const SECRET: &str = "hf_Zq9SECRETvalue";

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runtimes/upstream/8cef8201a")
        .join(rel)
}

fn q(p: &Path) -> String {
    format!("{:?}", p.display().to_string())
}

struct World {
    d: DaemonProc,
    dir: ShortDir,
}

/// A daemon with one profile `M1` whose `extra_args` are `extra` (a TOML array). The fake
/// runtime writes `said` to its stderr at each chat request.
async fn world(help: &str, extra: &str, said: &str) -> World {
    let (dir, control, cfg) = site(help, extra, said);
    let d = DaemonProc::start_config(control, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(15)).await,
        200,
        "{}",
        d.log()
    );
    World { d, dir }
}

/// The files of that world, its control port and its config.
fn site(help: &str, extra: &str, said: &str) -> (ShortDir, u16, String) {
    let dir = ShortDir::new("sf");
    std::fs::write(dir.0.join("help.txt"), help).unwrap();
    std::fs::write(dir.0.join("m.gguf"), b"GGUF\0\0\0\0").unwrap();
    let scenario = dir.0.join("scenario.toml");
    let text = format!("log_on_chat = [{said:?}]\n\n[[models]]\nid = \"M1\"\n");
    std::fs::write(&scenario, text).unwrap();
    std::fs::write(dir.0.join("r.jsonl"), "").unwrap();
    let env = format!(
        "{{ FAKE_SCENARIO = {}, FAKE_RECORD = {}, FAKE_HELP_FIXTURE = {}, FAKE_VERSION_FIXTURE = {} }}",
        q(&scenario),
        q(&dir.0.join("r.jsonl")),
        q(&dir.0.join("help.txt")),
        q(&fixture("version.txt")),
    );
    let (control, upstream) = (free_port(), free_port());
    let cfg = format!(
        "schema_version = 2\n\n[daemon]\nport = {control}\ndefault_runtime = \"r1\"\n\n\
         [security]\nrequire_auth = false\n\n[upstream]\nport = {upstream}\n\n\
         [oracle]\nreserve_vram_gb = 0.0\nreserve_ram_gb = 0.0\n\n\
         [runtimes.r1]\ntype = \"llama.cpp\"\nserver = {}\nenv = {env}\n\n\
         [profiles.M1]\nruntime = \"r1\"\nmodel = {}\nctx_size = 1024\n\
         est_vram_gb = 0.1\nest_ram_gb = 0.1\nextra_args = {extra}\n",
        q(fake_bin()),
        q(&dir.0.join("m.gguf")),
    );
    (dir, control, cfg)
}

fn upstream_help() -> String {
    std::fs::read_to_string(fixture("help.txt")).unwrap()
}

impl World {
    async fn get(&self, path: &str) -> String {
        let token = std::fs::read_to_string(self.d.runtime_dir().join("lazyllama/admin.token"));
        reqwest::Client::new()
            .get(self.d.url(path))
            .bearer_auth(token.unwrap().trim())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    async fn settled(&self) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let s: Value = serde_json::from_str(&self.get("/v1/status").await).unwrap();
            let h = s["runtime"]["health"].as_str().unwrap_or_default();
            if h == "healthy" || h.starts_with("unhealthy") {
                return;
            }
            assert!(Instant::now() < end, "{s}\n{}", self.d.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn chat(&self) -> (u16, String) {
        let body = json!({ "model": "M1", "messages": [{"role": "user", "content": "hi"}] });
        let r = reqwest::Client::new()
            .post(self.d.url("/v1/chat/completions"))
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    fn cli(&self, args: &[&str]) -> String {
        let cfg = self.d.config_path();
        let mut full = vec!["--config", cfg.to_str().unwrap()];
        full.extend_from_slice(args);
        let o = assert_cmd::Command::cargo_bin("lazyllama")
            .unwrap()
            .args(full)
            .env("HOME", &self.d.home.0)
            .env("XDG_RUNTIME_DIR", self.d.runtime_dir())
            .env_remove("XDG_CONFIG_HOME")
            .timeout(Duration::from_secs(120))
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }
}

/// The files under `dir`, but not those that must hold the value: the config that gives it and
/// the generated presets (and their backup) that hand it to the router.
fn holding(dir: &Path, secret: &str, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            holding(&p, secret, out);
        } else if !p.ends_with("config.toml")
            && !p.parent().is_some_and(|d| d.ends_with("presets"))
            && std::fs::read(&p).is_ok_and(|b| String::from_utf8_lossy(&b).contains(secret))
        {
            out.push(p);
        }
    }
}

/// Every place where the daemon or the CLI says or stores something.
async fn everything(w: &World) -> Vec<(String, String)> {
    let mut all = vec![
        ("status".to_string(), w.get("/v1/status").await),
        ("models".to_string(), w.get("/v1/models").await),
        ("daemon log".to_string(), w.d.log()),
    ];
    for args in [
        &["status"][..],
        &["profile", "show", "M1"],
        &["profile", "show", "M1", "--json"],
        &["config", "check"],
        &["config", "check", "--json"],
    ] {
        all.push((args.join(" "), w.cli(args)));
    }
    all
}

fn assert_hidden(all: &[(String, String)], secret: &str) {
    for (what, text) in all {
        assert!(!text.contains(secret), "{what} shows the value:\n{text}");
    }
}

/// Verifies: REQ-SEC-006/AC1, REQ-PROF-009/AC1
#[tokio::test(flavor = "multi_thread")]
async fn a_credential_named_value_is_never_shown_or_stored() {
    // a literal `-hft` value makes the config invalid (REQ-SEC-003/AC3); a secret-named file
    // option is the value that can still reach a runtime
    let extra = format!("[\"--ssl-key-file\", \"{SECRET}\"]");
    let w = world(&upstream_help(), &extra, &format!("token is {SECRET}")).await;
    w.settled().await;
    let (code, body) = w.chat().await;
    assert_eq!(code, 200, "{body}\n{}", w.d.log());
    let validated = w.cli(&["runtime", "validate", "r1", "--json"]);
    let mut all = everything(&w).await;
    all.push(("runtime validate".into(), validated.clone()));
    assert!(w.d.log().contains("token is <redacted>"), "{}", w.d.log());
    assert_hidden(&all, SECRET);
    let mut files = Vec::new();
    holding(&w.d.home.0, SECRET, &mut files);
    holding(&w.dir.0.join("state"), SECRET, &mut files);
    assert!(files.is_empty(), "{files:?}\n{validated}");
    // what does hold it is the owner's alone
    let presets = w.d.home.0.join(".local/state/lazyllama/presets");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&presets), 0o700);
    let files: Vec<_> = std::fs::read_dir(&presets).unwrap().flatten().collect();
    assert!(!files.is_empty());
    for f in &files {
        assert_eq!(mode(&f.path()), 0o600, "{}", f.path().display());
    }
    // there is a record to look at
    let records = w.d.home.0.join(".local/state/lazyllama");
    let mut hidden = Vec::new();
    holding(&records, "<redacted>", &mut hidden);
    assert!(!hidden.is_empty(), "no record was written: {validated}");
}

/// Verifies: REQ-SEC-006/AC1
///
/// The help of the build may give a credential option another short spelling.
#[tokio::test(flavor = "multi_thread")]
async fn a_spelling_that_only_the_probed_help_gives_is_a_secret_too() {
    let help = upstream_help().replace("-hft,  --hf-token", "-zz,   --hf-token");
    let extra = format!("[\"-zz\", \"{SECRET}\"]");
    let w = world(&help, &extra, "ready").await;
    w.settled().await;
    let validated = w.cli(&["runtime", "validate", "r1", "--json"]);
    let shown = w.cli(&["profile", "show", "M1", "--json"]);
    assert_hidden(&[("profile show".into(), shown)], SECRET);
    let mut files = Vec::new();
    holding(&w.d.home.0, SECRET, &mut files);
    assert!(files.is_empty(), "{files:?}\n{validated}");
}

/// Verifies: REQ-SEC-006/AC1, REQ-RT-008/AC1
///
/// A credential written wrongly is refused, and the refusal does not repeat it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_credential_is_refused_without_its_text() {
    for (extra, secret, why) in [
        (
            "[\"-hft\", \"--no-warmup-SECRET\"]",
            "--no-warmup-SECRET",
            "-hft",
        ),
        ("[\"-hft\", \"-abcSECRET\"]", "-abcSECRET", "-hft"),
        ("[\"--api-key sk-123SECRET\"]", "sk-123SECRET", "--api-key"),
        ("[\" -hft hf_SECRET1\"]", "hf_SECRET1", "-hft"),
        // the credential flag is not the first word of its entry
        (
            "[\"--no-mmap --api-key sk-2SECRET\"]",
            "sk-2SECRET",
            "--api-key",
        ),
        (
            "[\"--alias=x --api-key sk-3SECRET\"]",
            "sk-3SECRET",
            "--api-key",
        ),
        (
            "[\"--verbose\\t--hf-token=hf_4SECRET\"]",
            "hf_4SECRET",
            "--hf-token",
        ),
        (
            "[\"--alias\", \"x --api-key sk-5SECRET\"]",
            "sk-5SECRET",
            "--api-key",
        ),
        // a token that belongs to no flag is named by its place, never echoed
        ("[\"--api-key=\", \"sk-6SECRET\"]", "sk-6SECRET", "entry 2"),
    ] {
        let (dir, control, cfg) = site(&upstream_help(), extra, "ready");
        let d = DaemonProc::start_config(control, &cfg, &[]);
        assert_ne!(d.wait_healthz(Duration::from_secs(3)).await, 200, "{extra}");
        let w = World { d, dir };
        let all = vec![
            ("daemon log".to_string(), w.d.log()),
            ("config check".to_string(), w.cli(&["config", "check"])),
            (
                "config check --json".to_string(),
                w.cli(&["config", "check", "--json"]),
            ),
        ];
        assert_hidden(&all, secret);
        for (what, text) in &all[1..] {
            let refused = text.contains("CONFIG_INVALID") || text.contains("\"valid\":false");
            assert!(refused, "{extra} {what}: {text}");
            assert!(text.contains(why), "{extra} {what}: {text}");
        }
    }
}

/// Verifies: REQ-SEC-006/AC1
///
/// One value begins another: nothing of the longer one stays in a log line.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_begins_another_leaves_nothing_of_it() {
    let extra = "[\"--hf-token-file\", \"sk-Zpre\", \"--ssl-key-file\", \"sk-ZpreTAILSECRET\"]";
    let help = upstream_help() + "\n       --hf-token-file FNAME           a file with a token\n";
    let w = world(&help, extra, "it says sk-ZpreTAILSECRET").await;
    w.settled().await;
    let (code, body) = w.chat().await;
    assert_eq!(code, 200, "{body}\n{}", w.d.log());
    let end = Instant::now() + Duration::from_secs(10);
    while !w.d.log().contains("it says ") {
        assert!(Instant::now() < end, "{}", w.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_hidden(&[("daemon log".into(), w.d.log())], "TAILSECRET");
}

/// Verifies: REQ-SEC-006/AC1, REQ-RT-008/AC2
///
/// A mistyped flag that holds its value: the config cannot know it, and no output shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_mistyped_flag_that_holds_its_value_is_never_shown() {
    for extra in [
        "[\"--hf-tokn:sk-7SECRET\"]",
        "[\"--verbose\", '--zz\"sk-7SECRET']",
        "[\"-zzsk-7SECRET\"]",
    ] {
        let w = world(&upstream_help(), extra, "ready").await;
        w.settled().await;
        let (code, body) = w.chat().await;
        assert_ne!(code, 200, "{extra}: {body}");
        let mut all = everything(&w).await;
        all.push(("chat".into(), body));
        all.retain(|(what, _)| !what.starts_with("config check"));
        assert_hidden(&all, "sk-7SECRET");
        assert!(w.d.log().contains("extra_args entry"), "{}", w.d.log());
    }
}
