#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T4.8: the runtime fingerprint. The git facts and the libraries come from a build tree that
//! each test makes in a temp dir; the `--version` text is the committed upstream capture. No
//! test reads a real runtime's `.git` or libraries, and none starts a real `llama-server`.
mod common;

use common::runtime_rig::start_managed;
use lazyllama::config::{Channel, RuntimeDef};
use lazyllama::runtime::capability::{CapabilitySet, from_help};
use lazyllama::runtime::fingerprint::{Fingerprint, compute};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/runtimes");
const COMMIT: &str = "8cef8201a1b2c3d4e5f60718293a4b5c6d7e8f90";
const OTHER: &str = "8cef8201a0123456789abcdef0123456789abcde";

fn fixture(rel: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{rel}")).unwrap()
}

fn upstream_caps() -> CapabilitySet {
    from_help(
        &fixture("upstream/8cef8201a/help.txt"),
        &fixture("upstream/8cef8201a/version.txt"),
    )
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn def(root: Option<&Path>, server: &Path) -> RuntimeDef {
    RuntimeDef {
        kind: "llama.cpp".into(),
        server: server.to_path_buf(),
        bench: None,
        moe_trace: None,
        root: root.map(Path::to_path_buf),
        branch: None,
        repository: None,
        env: Default::default(),
        capability_overrides: Default::default(),
        channel: Channel::Stable,
        preset_globals: Default::default(),
        previous: None,
    }
}

fn write(path: &Path, text: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A build tree: `<root>/.git` (HEAD on `feature-x`, a loose ref, an origin with credentials)
/// and `<root>/build/bin` with the server, three libraries to hash and one file to ignore.
struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    server: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let git = root.join(".git");
    write(&git.join("HEAD"), b"ref: refs/heads/feature-x\n");
    write(
        &git.join("refs/heads/feature-x"),
        format!("{COMMIT}\n").as_bytes(),
    );
    write(
        &git.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = https://user:tok3n@example.com/org/llama.cpp.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    let bin = root.join("build/bin");
    let server = bin.join("llama-server");
    write(&server, b"#!/bin/sh\nexit 0\n");
    write(&bin.join("libllama.so"), b"llama bytes");
    write(&bin.join("libggml-base.so"), b"ggml base bytes");
    write(&bin.join("libggml-cuda.so"), b"ggml cuda bytes");
    write(&bin.join("libother.so"), b"not a llama or ggml library");
    Tree {
        _dir: dir,
        root,
        server,
    }
}

fn value<T: Clone>(f: &lazyllama::runtime::fingerprint::Sourced<T>, what: &str) -> T {
    assert!(!f.source.is_empty(), "{what} has no source");
    f.value
        .clone()
        .unwrap_or_else(|| panic!("{what} is null: {}", f.source))
}

/// Verifies: REQ-RT-006/AC1, REQ-RT-006/AC2
#[tokio::test]
async fn fixture_tree_yields_fields_with_sources() {
    let t = tree();
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    assert_eq!(value(&fp.runtime_id, "runtime_id"), "upstream");
    assert_eq!(
        value(&fp.repository, "repository"),
        "https://example.com/org/llama.cpp.git",
        "userinfo is stripped"
    );
    assert_eq!(value(&fp.branch, "branch"), "feature-x");
    assert_eq!(value(&fp.commit, "commit"), COMMIT);
    assert_eq!(
        value(&fp.server_sha256, "server_sha256"),
        sha_hex(b"#!/bin/sh\nexit 0\n")
    );
    assert_eq!(
        value(&fp.libs, "libs"),
        vec![
            ("libggml-base.so".to_string(), sha_hex(b"ggml base bytes")),
            ("libggml-cuda.so".to_string(), sha_hex(b"ggml cuda bytes")),
            ("libllama.so".to_string(), sha_hex(b"llama bytes")),
        ]
    );
    assert_eq!(value(&fp.compiler, "compiler"), "GNU 13.3.0");
    let caps = value(&fp.capabilities, "capabilities");
    assert_eq!(caps.build(), Some("9105 (8cef8201a)"));
    assert!(caps.has("native_router"));
    // The source of a git fact names the file that gave it.
    assert!(
        fp.commit.source.contains("refs/heads/feature-x"),
        "{}",
        fp.commit.source
    );
    assert!(
        fp.repository.source.contains("config"),
        "{}",
        fp.repository.source
    );
    // No credential reaches a record.
    let json = serde_json::to_string(&fp).unwrap();
    assert!(!json.contains("tok3n") && !json.contains("user:"), "{json}");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn unknown_fields_are_null_with_reason() {
    let dir = tempfile::tempdir().unwrap();
    let server = dir.path().join("missing/llama-server");
    let fp = compute("ghost", &def(None, &server), CapabilitySet::default()).await;
    for (name, null, reason) in [
        (
            "repository",
            fp.repository.value.is_none(),
            &fp.repository.source,
        ),
        ("branch", fp.branch.value.is_none(), &fp.branch.source),
        ("commit", fp.commit.value.is_none(), &fp.commit.source),
        (
            "server_sha256",
            fp.server_sha256.value.is_none(),
            &fp.server_sha256.source,
        ),
        ("libs", fp.libs.value.is_none(), &fp.libs.source),
        (
            "build_date",
            fp.build_date.value.is_none(),
            &fp.build_date.source,
        ),
        ("compiler", fp.compiler.value.is_none(), &fp.compiler.source),
        (
            "cuda_version",
            fp.cuda_version.value.is_none(),
            &fp.cuda_version.source,
        ),
    ] {
        assert!(null, "{name} must be null, not a guess");
        assert!(reason.len() > 8, "{name} has no reason: {reason:?}");
    }
    assert!(
        fp.server_sha256.source.contains("llama-server"),
        "{}",
        fp.server_sha256.source
    );
    assert!(fp.commit.source.contains("root"), "{}", fp.commit.source);
    // The id is known from the config: it is not null.
    assert_eq!(value(&fp.runtime_id, "runtime_id"), "ghost");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn fields_the_version_text_does_not_carry_are_null() {
    let t = tree();
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    // The upstream capture prints a compiler but no build date and no CUDA toolkit version.
    assert!(fp.build_date.value.is_none());
    assert!(
        fp.build_date.source.contains("--version"),
        "{}",
        fp.build_date.source
    );
    assert!(fp.cuda_version.value.is_none());
    assert!(
        fp.cuda_version.source.contains("--version"),
        "{}",
        fp.cuda_version.source
    );
}

/// Verifies: REQ-RT-006/AC1, REQ-RT-006/AC2
#[tokio::test]
async fn detached_head_gives_commit_and_null_branch_with_reason() {
    let t = tree();
    write(&t.root.join(".git/HEAD"), format!("{OTHER}\n").as_bytes());
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    assert_eq!(value(&fp.commit, "commit"), OTHER);
    assert!(fp.branch.value.is_none());
    assert!(
        fp.branch.source.contains("detached"),
        "{}",
        fp.branch.source
    );
}

/// Verifies: REQ-RT-006/AC1
#[tokio::test]
async fn packed_refs_and_a_worktree_file_resolve() {
    let t = tree();
    // The branch ref exists only in packed-refs, and `.git` is a file that points to the gitdir.
    std::fs::remove_file(t.root.join(".git/refs/heads/feature-x")).unwrap();
    write(
        &t.root.join(".git/packed-refs"),
        format!(
            "# pack-refs with: peeled\n{OTHER} refs/heads/other\n{COMMIT} refs/heads/feature-x\n"
        )
        .as_bytes(),
    );
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    assert_eq!(value(&fp.commit, "commit"), COMMIT);
    assert!(
        fp.commit.source.contains("packed-refs"),
        "{}",
        fp.commit.source
    );

    let wt = t.root.parent().unwrap().join("wt");
    let gitdir = t.root.join(".git/worktrees/wt");
    write(&gitdir.join("HEAD"), b"ref: refs/heads/wt-branch\n");
    write(&gitdir.join("commondir"), b"../..\n");
    write(
        &t.root.join(".git/refs/heads/wt-branch"),
        format!("{OTHER}\n").as_bytes(),
    );
    write(
        &wt.join(".git"),
        format!("gitdir: {}\n", gitdir.display()).as_bytes(),
    );
    let fp = compute("upstream", &def(Some(&wt), &t.server), upstream_caps()).await;
    assert_eq!(value(&fp.branch, "branch"), "wt-branch");
    assert_eq!(value(&fp.commit, "commit"), OTHER);
    // The origin lives in the common dir's config.
    assert_eq!(
        value(&fp.repository, "repository"),
        "https://example.com/org/llama.cpp.git"
    );
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn without_a_git_dir_the_config_gives_repository_and_branch() {
    let t = tree();
    std::fs::remove_dir_all(t.root.join(".git")).unwrap();
    let mut d = def(Some(&t.root), &t.server);
    d.repository = Some("https://ci:secret9@example.org/fork.git".into());
    d.branch = Some("perf".into());
    let fp = compute("fork", &d, upstream_caps()).await;
    assert_eq!(
        value(&fp.repository, "repository"),
        "https://example.org/fork.git"
    );
    assert!(
        fp.repository.source.contains("config"),
        "{}",
        fp.repository.source
    );
    assert_eq!(value(&fp.branch, "branch"), "perf");
    assert!(fp.commit.value.is_none());
    assert!(fp.commit.source.contains(".git"), "{}", fp.commit.source);
    assert!(!serde_json::to_string(&fp).unwrap().contains("secret9"));
}

/// Verifies: REQ-RT-006/AC1
#[tokio::test]
async fn a_large_library_is_hashed_without_reading_it_whole() {
    let t = tree();
    // 70 MiB of a repeating pattern: the hash must match a reference computed in chunks.
    let big = t.server.parent().unwrap().join("libggml-big.so");
    let chunk = vec![0xA5u8; 1 << 20];
    let mut h = Sha256::new();
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&big).unwrap();
        for _ in 0..70 {
            f.write_all(&chunk).unwrap();
            h.update(&chunk);
        }
    }
    let want: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    let libs = value(&fp.libs, "libs");
    assert!(libs.contains(&("libggml-big.so".to_string(), want)));
}

fn dump_fingerprint(text: &str) -> serde_json::Value {
    let (_, json) = text
        .split_once("--- RUNTIME FINGERPRINT ---\n")
        .unwrap_or_else(|| panic!("the crash dump has no fingerprint section:\n{text}"));
    serde_json::from_str(json.trim()).unwrap()
}

/// Verifies: REQ-RT-007/AC1
#[tokio::test]
async fn crash_dump_carries_fingerprint() {
    let m = start_managed(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"crash_after\"\nchunks = 0\n",
        &[],
    );
    assert_eq!(
        m.d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        m.d.log()
    );
    let status = || async {
        reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let end = Instant::now() + Duration::from_secs(15);
    while status().await["runtime"]["health"] != "healthy" {
        assert!(
            Instant::now() < end,
            "runtime never healthy:\n{}",
            m.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The real crash: the runtime dies while it answers a request.
    let _ = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .header("content-type", "application/json")
        .send()
        .await;
    while status().await["daemon_state"] != "CRASHED" {
        assert!(Instant::now() < end, "state never CRASHED:\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Ctrl+D in the TUI posts the dump text; the daemon writes it with the fingerprint.
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .post(m.d.url("/admin/crash-dump"))
        .bearer_auth(token.trim())
        .json(&serde_json::json!({"timestamp": "20260101_000000", "content": "--- DUMP ---\n"}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let file =
        m.d.home
            .0
            .join(".local/state/lazyllama/crash/lazyllama_crash_20260101_000000.txt");
    let end = Instant::now() + Duration::from_secs(10);
    let text = loop {
        match std::fs::read_to_string(&file) {
            Ok(t) if t.contains("RUNTIME FINGERPRINT") => break t,
            _ => {
                assert!(Instant::now() < end, "no crash dump at {}", file.display());
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    assert!(
        text.starts_with("--- DUMP ---"),
        "the dump text stays first"
    );
    let fp = dump_fingerprint(&text);
    let server = Path::new(&m.marker)
        .parent()
        .unwrap()
        .join("fake-llama-server");
    assert_eq!(
        fp["server_sha256"]["value"],
        sha_hex(&std::fs::read(&server).unwrap())
    );
    assert_eq!(fp["compiler"]["value"], "rustc");
    assert!(fp["runtime_id"]["value"].is_string());
    assert!(fp["capabilities"]["value"]["capabilities"]["native_router"].is_object());
    // The type round-trips: every field is `{value, source}`.
    for k in [
        "repository",
        "branch",
        "commit",
        "libs",
        "build_date",
        "cuda_version",
    ] {
        assert!(
            fp[k]["source"].as_str().is_some_and(|s| !s.is_empty()),
            "{k}: {fp}"
        );
    }
    let _: Option<Fingerprint> = None;
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn labels_no_captured_binary_prints_are_not_parsed() {
    let t = tree();
    let version = "version: 1 (abc)\nbuild date: 2026-01-01\nCUDA version: 12.4\nbuilt with GNU 13.3.0 for Linux x86_64\n";
    let caps = from_help(&fixture("upstream/8cef8201a/help.txt"), version);
    let fp = compute("upstream", &def(Some(&t.root), &t.server), caps).await;
    let why = "not reported by `--version` (no fixture-verified line)";
    assert!(fp.build_date.value.is_none(), "{:?}", fp.build_date);
    assert_eq!(fp.build_date.source, why);
    assert!(fp.cuda_version.value.is_none(), "{:?}", fp.cuda_version);
    assert_eq!(fp.cuda_version.source, why);
}

/// Verifies: REQ-RT-006/AC1
#[tokio::test]
async fn compiler_is_read_from_the_captured_version_line() {
    let t = tree();
    let fp = compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await;
    assert_eq!(fp.compiler.value.as_deref(), Some("GNU 13.3.0"));
    assert!(
        fp.compiler
            .source
            .contains("built with GNU 13.3.0 for Linux x86_64")
    );
}

// --- hostile and odd inputs (review of T4.8) ---

fn assert_null_with(f: &lazyllama::runtime::fingerprint::Sourced<String>, what: &str, word: &str) {
    assert!(f.value.is_none(), "{what} must be null: {f:?}");
    assert!(
        f.source.contains(word),
        "{what} reason lacks {word:?}: {}",
        f.source
    );
}

async fn git_of(t: &Tree) -> Fingerprint {
    compute("upstream", &def(Some(&t.root), &t.server), upstream_caps()).await
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn a_ref_that_leaves_refs_is_refused() {
    let t = tree();
    // A real commit file outside refs/: the name must be refused, not followed.
    write(
        &t.root.parent().unwrap().join("x"),
        format!("{COMMIT}\n").as_bytes(),
    );
    write(&t.root.join(".git/HEAD"), b"ref: ../../x\n");
    let fp = git_of(&t).await;
    assert_null_with(&fp.commit, "commit", "refs/");
    write(&t.root.join(".git/HEAD"), b"ref: refs/heads/../../../x\n");
    assert_null_with(&git_of(&t).await.commit, "commit", "refs/");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn an_absolute_ref_is_refused() {
    let t = tree();
    let abs = t.root.parent().unwrap().join("abs");
    write(&abs, format!("{COMMIT}\n").as_bytes());
    write(
        &t.root.join(".git/HEAD"),
        format!("ref: {}\n", abs.display()).as_bytes(),
    );
    assert_null_with(&git_of(&t).await.commit, "commit", "refs/");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn a_device_as_a_ref_is_never_read() {
    let t = tree();
    write(&t.root.join(".git/HEAD"), b"ref: /dev/zero\n");
    let fp = git_of(&t).await; // reading /dev/zero would never end
    assert_null_with(&fp.commit, "commit", "refs/");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn a_fifo_is_never_opened() {
    let t = tree();
    let head = t.root.join(".git/HEAD");
    std::fs::remove_file(&head).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&head)
            .status()
            .unwrap()
            .success()
    );
    let fp = tokio::time::timeout(Duration::from_secs(10), git_of(&t))
        .await
        .expect("a FIFO blocked the fingerprint");
    assert_null_with(&fp.commit, "commit", "not a regular file");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn an_oversized_git_file_is_null_with_reason() {
    let t = tree();
    let mut big = b"ref: refs/heads/".to_vec();
    big.resize(9 << 20, b'a');
    write(&t.root.join(".git/HEAD"), &big);
    assert_null_with(&git_of(&t).await.commit, "commit", "larger than");
    // The same cap holds for config and packed-refs.
    write(&t.root.join(".git/HEAD"), b"ref: refs/heads/feature-x\n");
    write(&t.root.join(".git/config"), &vec![b'#'; 9 << 20]);
    let fp = git_of(&t).await;
    assert_null_with(&fp.repository, "repository", "larger than");
    assert_eq!(
        value(&fp.commit, "commit"),
        COMMIT,
        "the other facts are kept"
    );
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn a_ref_file_that_names_a_ref_and_a_symlink_loop_are_null() {
    let t = tree();
    write(
        &t.root.join(".git/refs/heads/feature-x"),
        b"ref: refs/heads/other\n",
    );
    assert!(git_of(&t).await.commit.value.is_none());
    let p = t.root.join(".git/refs/heads/feature-x");
    std::fs::remove_file(&p).unwrap();
    std::os::unix::fs::symlink(&p, &p).unwrap();
    let fp = git_of(&t).await;
    assert!(fp.commit.value.is_none());
    assert!(!fp.commit.source.is_empty());
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn gitdir_and_commondir_must_be_directories() {
    let t = tree();
    let file = t.root.parent().unwrap().join("afile");
    write(&file, b"x");
    let wt = t.root.parent().unwrap().join("wt");
    write(
        &wt.join(".git"),
        format!("gitdir: {}\n", file.display()).as_bytes(),
    );
    let fp = compute("u", &def(Some(&wt), &t.server), upstream_caps()).await;
    assert_null_with(&fp.commit, "commit", "not a directory");
    let gitdir = t.root.join(".git/worktrees/wt");
    write(&gitdir.join("HEAD"), b"ref: refs/heads/feature-x\n");
    write(
        &gitdir.join("commondir"),
        format!("{}\n", file.display()).as_bytes(),
    );
    write(
        &wt.join(".git"),
        format!("gitdir: {}\n", gitdir.display()).as_bytes(),
    );
    let fp = compute("u", &def(Some(&wt), &t.server), upstream_caps()).await;
    assert_null_with(&fp.commit, "commit", "not a directory");
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn no_credential_survives_in_any_url_form() {
    let t = tree();
    std::fs::remove_dir_all(t.root.join(".git")).unwrap();
    let cases: [(&str, Option<&str>); 7] = [
        (
            "https://user:tok3n@host.example/p.git",
            Some("https://host.example/p.git"),
        ),
        (
            "ssh://git@host.example/p.git",
            Some("ssh://host.example/p.git"),
        ),
        ("git@host.example:org/r.git", Some("host.example:org/r.git")),
        (
            "user:tok3n@host.example:org/r.git",
            Some("host.example:org/r.git"),
        ),
        (
            "https://u:p@ss@tok3n@host.example/p.git",
            Some("https://host.example/p.git"),
        ),
        ("https://u:pa/tok3n@host.example/p.git", None),
        ("https://host.example/@tok3n/x.git", None),
    ];
    for (raw, want) in cases {
        let mut d = def(Some(&t.root), &t.server);
        d.repository = Some(raw.to_string());
        let fp = compute("fork", &d, upstream_caps()).await;
        assert_eq!(fp.repository.value.as_deref(), want, "{raw}");
        if want.is_none() {
            assert_eq!(
                fp.repository.source, "repository URL not parsed; withheld",
                "{raw}"
            );
        }
        let json = serde_json::to_string(&fp).unwrap();
        assert!(!json.contains("tok3n"), "{raw}: {json}");
    }
}

/// A full SHA that the upstream `--version` text (`8cef8201a`) is no prefix of.
const UNRELATED: &str = "0123456789abcdef0123456789abcdef01234567";

/// Verifies: REQ-RT-006/AC1, REQ-RT-006/AC2
///
/// The binary says which commit it is; a checkout that says otherwise has moved on, and its
/// branch with it.
#[tokio::test]
async fn a_checkout_that_disagrees_with_the_binary_is_not_believed() {
    let t = tree();
    write(
        &t.root.join(".git/refs/heads/feature-x"),
        format!("{UNRELATED}\n").as_bytes(),
    );
    let d = def(Some(&t.root), &t.server);
    let fp = compute("upstream", &d, upstream_caps()).await;
    assert_eq!(value(&fp.commit, "commit"), "8cef8201a");
    for said in ["8cef8201a", UNRELATED, "--version"] {
        assert!(fp.commit.source.contains(said), "{}", fp.commit.source);
    }
    assert!(fp.branch.value.is_none(), "{:?}", fp.branch.value);
    assert!(
        fp.branch.source.contains("disagrees"),
        "{}",
        fp.branch.source
    );

    let mut declared = d.clone();
    declared.branch = Some("perf".into());
    let fp = compute("upstream", &declared, upstream_caps()).await;
    assert_eq!(value(&fp.branch, "branch"), "perf");
    assert!(fp.branch.source.contains("config"), "{}", fp.branch.source);
}

/// Verifies: REQ-RT-006/AC2
#[tokio::test]
async fn an_agreeing_commit_is_confirmed_and_a_silent_binary_says_so() {
    let t = tree();
    let d = def(Some(&t.root), &t.server);
    let fp = compute("upstream", &d, upstream_caps()).await;
    assert_eq!(value(&fp.commit, "commit"), COMMIT);
    assert!(
        fp.commit.source.contains("confirms"),
        "{}",
        fp.commit.source
    );

    let silent = from_help(
        &fixture("upstream/8cef8201a/help.txt"),
        "version: 0 (unknown)\n",
    );
    let fp = compute("upstream", &d, silent).await;
    assert_eq!(value(&fp.commit, "commit"), COMMIT);
    assert_eq!(value(&fp.branch, "branch"), "feature-x");
    assert!(
        fp.commit.source.contains("did not confirm"),
        "{}",
        fp.commit.source
    );
}

/// Verifies: REQ-RT-006/AC2
///
/// Without a git tree the commit stays null; the reason names what the binary reports.
#[tokio::test]
async fn without_a_git_tree_the_reason_names_the_binarys_commit() {
    let t = tree();
    let fp = compute("upstream", &def(None, &t.server), upstream_caps()).await;
    assert!(fp.commit.value.is_none());
    assert!(
        fp.commit.source.contains("8cef8201a"),
        "{}",
        fp.commit.source
    );
}

/// Verifies: REQ-CFG-008/AC2
///
/// The dump goes under `storage.data_dir`, private to the owner, and nothing goes to `$HOME`.
#[tokio::test]
async fn a_crash_dump_is_written_under_the_data_dir_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    use common::daemon_proc::free_port;
    let (port, upstream) = (free_port(), free_port());
    let cfg = format!(
        "schema_version = 2\n[daemon]\nport = {port}\nservice_name = \"lazyllama-test-none\"\n\
         [upstream]\nport = {upstream}\n[security]\nrequire_auth = false\n\
         [storage]\ndata_dir = {:?}\n",
        data.display().to_string()
    );
    let d = common::DaemonProc::start_config(port, &cfg, &[]);
    assert_eq!(
        d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        d.log()
    );
    let token = std::fs::read_to_string(d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .post(d.url("/admin/crash-dump"))
        .bearer_auth(token.trim())
        .json(&serde_json::json!({"timestamp": "20260102_000000", "content": "dump\n"}))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success());
    let file = data.join("crash/lazyllama_crash_20260102_000000.txt");
    let end = Instant::now() + Duration::from_secs(10);
    while !std::fs::read_to_string(&file).is_ok_and(|t| t.contains("RUNTIME FINGERPRINT")) {
        assert!(Instant::now() < end, "no crash dump: {}", d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&data.join("crash")), 0o700);
    assert!(
        !d.home
            .0
            .join("lazyllama_crash_20260102_000000.txt")
            .exists()
    );
}
