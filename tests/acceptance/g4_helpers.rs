//! G4: a CPU-only embedding helper outlives every main-runtime switch and serves byte-exact
//! (REQ-RT-023/AC1, AC2, AC4; REQ-PRX-021/AC1, AC2).

use crate::g4_site::{EMBED_BODY, G4Daemon, Opts, World};
use crate::harness::{POLL, START_TIMEOUT, is_alive};
use std::time::Instant;

/// `argv` holds `flag value` as two items or `flag=value` as one.
fn has_flag_value(argv: &[String], flags: &[&str], value: &str) -> bool {
    argv.windows(2)
        .any(|w| flags.contains(&w[0].as_str()) && w[1] == value)
        || argv
            .iter()
            .any(|a| flags.iter().any(|f| a == &format!("{f}={value}")))
}

/// Step 1: how the helper was started. Returns the fake helper's PID.
async fn assert_helper_started_cpu_only(w: &World, daemon: &G4Daemon) -> u32 {
    // The PID is in the status before the new process has written its records (env comes last).
    let deadline = Instant::now() + START_TIMEOUT;
    let recorded = |(pid, _): &(u32, Vec<String>)| w.a.env_of(*pid).is_some();
    while !w.a.helper_starts().iter().any(recorded) && Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
    }
    let helpers = w.a.helper_starts();
    assert_eq!(
        helpers.len(),
        1,
        "expected one helper process start: {helpers:?}"
    );
    let (helper_pid, argv) = &helpers[0];
    assert!(
        argv.iter().any(|a| a == "--embedding"),
        "argv lacks --embedding: {argv:?}"
    );
    assert!(
        has_flag_value(argv, &["--alias"], "embed"),
        "argv lacks --alias embed: {argv:?}"
    );
    assert!(
        has_flag_value(argv, &["--n-gpu-layers", "-ngl"], "0"),
        "argv lacks --n-gpu-layers 0 (a helper uses no GPU): {argv:?}"
    );
    assert!(
        has_flag_value(argv, &["--host"], "127.0.0.1"),
        "argv lacks --host 127.0.0.1: {argv:?}"
    );
    assert!(
        has_flag_value(argv, &["--port"], &w.site.helper_port.to_string()),
        "argv lacks --port {}: {argv:?}",
        w.site.helper_port
    );
    let env = w.a.env_of(*helper_pid).expect("the helper's env record");
    assert_eq!(
        env.get("CUDA_VISIBLE_DEVICES").and_then(|v| v.as_str()),
        Some(""),
        "the helper env must hide every GPU with CUDA_VISIBLE_DEVICES=\"\": {env:?}"
    );
    let status = daemon.status().await;
    let entry = &status["helpers"]["embed"];
    assert_eq!(entry["role"], "embedding", "status.helpers.embed: {entry}");
    assert_eq!(
        entry["port"].as_u64(),
        Some(u64::from(w.site.helper_port)),
        "status.helpers.embed.port: {entry}"
    );
    *helper_pid
}

/// Step 3: the embeddings request and response are forwarded byte for byte.
async fn assert_embeddings_byte_exact(w: &World, daemon: &G4Daemon) {
    let request =
        "{\"model\":\"embed\",  \"input\":[\"hello  world\"],\"encoding_format\":\"float\"}";
    let resp = daemon
        .client
        .post(daemon.url("/v1/embeddings"))
        .header("content-type", "application/json")
        .body(request)
        .send()
        .await
        .expect("POST /v1/embeddings");
    assert_eq!(resp.status().as_u16(), 200, "{}", daemon.logs());
    let body = resp.bytes().await.expect("embeddings body");
    assert_eq!(
        String::from_utf8_lossy(&body),
        EMBED_BODY,
        "the embeddings body is not the fake's body byte for byte"
    );
    let seen = w.a.requests("/v1/embeddings");
    assert_eq!(
        seen.len(),
        1,
        "the helper saw {} embeddings requests",
        seen.len()
    );
    assert_eq!(
        seen[0]["body"].as_str(),
        Some(request),
        "the helper did not receive the request body byte for byte"
    );
    assert!(
        w.b.requests("/v1/embeddings").is_empty(),
        "runtime b received an embeddings request"
    );
}

/// Verifies: REQ-RT-023/AC1, REQ-RT-023/AC2, REQ-RT-023/AC4, REQ-PRX-021/AC1, REQ-PRX-021/AC2
///
/// An embedding helper `embed` on runtime `a`:
/// 1. its argv has `--embedding`, `--alias embed`, `--n-gpu-layers 0`, `--host 127.0.0.1` and
///    its port; its env record has `CUDA_VISIBLE_DEVICES` set to the empty string;
/// 2. `runtime use b` and `runtime use a` leave its PID the same, alive, and in `/v1/status`;
/// 3. `POST /v1/embeddings` with `"model":"embed"` returns the fake's body byte for byte,
///    and the helper received the request body byte for byte;
/// 4. a `model` that names no helper gets 404 `MODEL_NOT_FOUND`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g4_embedding_helper_is_cpu_only_survives_switches_and_serves_byte_exact() {
    let w = World::new(
        "g4helper",
        "a",
        "b",
        Opts {
            helper: true,
            ..Opts::default()
        },
    );
    let daemon = w.launch().await;
    let status_pid = daemon.wait_helper("embed").await;

    let helper_pid = assert_helper_started_cpu_only(&w, &daemon).await;
    let helper_pid = &helper_pid;

    // 2: the helper survives A -> B -> A
    for id in ["b", "a"] {
        let out = w.site.cli(&["runtime", "use", id]).await;
        assert_eq!(out.code(), Some(0), "runtime use {id}: {}", out.text());
        assert!(
            is_alive(*helper_pid),
            "the helper (pid {helper_pid}) died during `runtime use {id}`\n{}",
            daemon.logs()
        );
        assert_eq!(
            daemon.wait_helper("embed").await,
            status_pid,
            "the helper PID in /v1/status changed during `runtime use {id}`"
        );
    }
    assert_eq!(
        w.a.helper_starts().len(),
        1,
        "the helper was started again during the switches"
    );
    assert!(
        w.b.helper_starts().is_empty(),
        "the helper was started on runtime b"
    );

    assert_embeddings_byte_exact(&w, &daemon).await;

    // 4: a model that names no helper
    let resp = daemon
        .client
        .post(daemon.url("/v1/embeddings"))
        .json(&serde_json::json!({"model": "no-such-helper", "input": "x"}))
        .send()
        .await
        .expect("POST /v1/embeddings (unknown model)");
    assert_eq!(resp.status().as_u16(), 404, "unknown helper model");
    let err: serde_json::Value = resp.json().await.expect("error body is JSON");
    assert_eq!(
        err["error"]["code"], "MODEL_NOT_FOUND",
        "error envelope: {err}"
    );
    assert_eq!(
        w.a.requests("/v1/embeddings").len(),
        1,
        "the unknown model reached a helper"
    );
}
