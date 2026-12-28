#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! T3.5: the daemon owns the runtime in managed mode; nothing of it survives the daemon.
mod common;

use common::runtime_rig::{
    Managed, cmdline, fake_nvidia_smi, live_in_group, live_with_marker, start_managed,
    start_managed_server,
};
use std::time::{Duration, Instant};

const WORKER: &str = "fork_worker = true\n";

async fn ready(m: &Managed) {
    assert_eq!(
        m.d.wait_healthz(Duration::from_secs(10)).await,
        200,
        "{}",
        m.d.log()
    );
}

/// Wait until the runtime tree exists (guard + router, and a forked worker when `worker`).
async fn wait_tree_of(m: &Managed, worker_wanted: bool) -> Vec<common::runtime_rig::Proc> {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let procs = live_with_marker(&m.marker);
        let pgrps: Vec<u32> = procs.iter().map(|p| p.pgrp).collect();
        let worker = pgrps
            .iter()
            .any(|g| live_in_group(*g).len() >= 2 && *g != m.d.pid());
        if procs.len() >= 2 && (worker || !worker_wanted) {
            return procs;
        }
        assert!(Instant::now() < end, "no runtime tree:\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_tree(m: &Managed) -> Vec<common::runtime_rig::Proc> {
    wait_tree_of(m, false).await
}

async fn wait_tree_worker(m: &Managed) -> Vec<common::runtime_rig::Proc> {
    wait_tree_of(m, true).await
}

/// Everything of the runtime tree, by marker and by process group (the worker shares the group).
fn survivors(marker: &str, groups: &[u32]) -> Vec<u32> {
    let mut v: Vec<u32> = live_with_marker(marker).iter().map(|p| p.pid).collect();
    for g in groups {
        v.extend(live_in_group(*g).iter().map(|p| p.pid));
    }
    v.sort_unstable();
    v.dedup();
    v
}

fn runtime_groups(m: &Managed, procs: &[common::runtime_rig::Proc]) -> Vec<u32> {
    procs
        .iter()
        .map(|p| p.pgrp)
        .filter(|g| *g != m.d.pid())
        .collect()
}

async fn gone_within(marker: &str, groups: &[u32], budget: Duration) -> Vec<u32> {
    let end = Instant::now() + budget;
    loop {
        let s = survivors(marker, groups);
        if s.is_empty() || Instant::now() >= end {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn daemon_sigkill_leaves_no_runtime_tree_within_2s() {
    let mut m = start_managed(WORKER, &[]);
    ready(&m).await;
    let procs = wait_tree_worker(&m).await;
    let groups = runtime_groups(&m, &procs);
    m.d.child.kill().unwrap();
    m.d.child.wait().unwrap();
    let left = gone_within(&m.marker, &groups, Duration::from_secs(2)).await;
    assert!(left.is_empty(), "survivors after 2 s: {left:?}");
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn daemon_sigterm_stops_runtime_tree() {
    let mut m = start_managed(WORKER, &[]);
    ready(&m).await;
    let procs = wait_tree_worker(&m).await;
    let groups = runtime_groups(&m, &procs);
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(m.d.pid() as i32).unwrap(),
        rustix::process::Signal::TERM,
    )
    .unwrap();
    let code = common::wait_exit(&mut m.d.child, Duration::from_secs(15)).expect("daemon exits");
    assert_eq!(code.code(), Some(0), "{}", m.d.log());
    let left = gone_within(&m.marker, &groups, Duration::from_secs(2)).await;
    assert!(left.is_empty(), "survivors: {left:?}");
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn runtime_survives_past_blocking_pool_keepalive() {
    let m = start_managed("", &[]);
    ready(&m).await;
    let first = wait_tree(&m).await;
    tokio::time::sleep(Duration::from_secs(15)).await; // tokio's blocking-pool keep-alive is 10 s
    let now = live_with_marker(&m.marker);
    for p in first {
        assert!(
            now.iter().any(|q| q.pid == p.pid),
            "runtime pid {} died",
            p.pid
        );
    }
}

/// Verifies: REQ-SEC-009/AC1, REQ-SEC-009/AC2
#[tokio::test]
async fn runtime_binds_loopback_with_api_key() {
    let m = start_managed("", &[]);
    ready(&m).await;
    let procs = wait_tree(&m).await;
    let router = procs
        .iter()
        .map(|p| cmdline(p.pid))
        .find(|c| c.contains("fake-llama-server") && !c.contains("runtime-guard"))
        .expect("router cmdline");
    assert!(router.contains("--host 127.0.0.1"), "{router}");
    assert!(
        router.contains(&format!("--port {}", m.runtime_port)),
        "{router}"
    );
    assert!(router.contains("--models-max 1"), "{router}");
    // The key travels in a 0600 file, never on a command line other users can read (/proc).
    assert!(
        !router.contains("--api-key "),
        "key on the command line: {router}"
    );
    let key_file = router
        .split("--api-key-file ")
        .nth(1)
        .and_then(|r| r.split(' ').next())
        .expect("--api-key-file <path>")
        .to_string();
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{key_file}");
    for p in live_with_marker(&m.marker) {
        let key = std::fs::read_to_string(&key_file).unwrap();
        assert!(
            !cmdline(p.pid).contains(key.trim()),
            "key visible in /proc/{}/cmdline",
            p.pid
        );
    }
    let direct = reqwest::get(format!("http://127.0.0.1:{}/v1/models", m.runtime_port))
        .await
        .unwrap();
    assert_eq!(
        direct.status(),
        401,
        "the runtime refuses callers without the per-start key"
    );
    let via = reqwest::get(m.d.url("/v1/models")).await.unwrap();
    assert_eq!(via.status(), 200, "the daemon holds the key: {}", m.d.log());
}

/// Verifies: REQ-DMN-011/AC1
#[tokio::test]
async fn runtime_output_lands_in_log_ring() {
    let m = start_managed("", &[]);
    ready(&m).await;
    wait_tree(&m).await;
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let v: serde_json::Value = reqwest::Client::new()
            .get(m.d.url("/admin/session"))
            .bearer_auth(token.trim())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let logs = v["recent_logs"].to_string();
        if logs.contains("FAKE_LISTENING") {
            break;
        }
        assert!(Instant::now() < end, "runtime stdout not captured: {logs}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Verifies: REQ-RT-016/AC1
#[tokio::test]
async fn health_timeout_marks_unhealthy() {
    let m = start_managed(
        "[routes.\"GET /health\"]\nkind = \"hang_before_headers\"\n",
        &[],
    );
    ready(&m).await;
    let end = Instant::now() + Duration::from_secs(15);
    // a runtime that never started reports "unhealthy" too: its own record proves that it runs
    let record = std::path::Path::new(&m.marker).with_file_name("fake-llama-server.record.jsonl");
    while !std::fs::read_to_string(&record)
        .unwrap()
        .contains("\"kind\":\"argv\"")
    {
        assert!(Instant::now() < end, "no runtime started:\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    loop {
        let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let h = v["runtime"]["health"].as_str().unwrap_or("").to_string();
        if h.starts_with("unhealthy") {
            break;
        }
        assert!(Instant::now() < end, "health never unhealthy: {v}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Verifies: REQ-PROC-008/AC1, REQ-MIG-007/AC5
#[tokio::test]
async fn emergency_stop_reports_vram_before_and_after() {
    let smi = fake_nvidia_smi(&[3000, 200]);
    let path = format!("{}:{}", smi.0.display(), std::env::var("PATH").unwrap());
    let m = start_managed(WORKER, &[("PATH", &path)]);
    ready(&m).await;
    let procs = wait_tree_worker(&m).await;
    let groups = runtime_groups(&m, &procs);
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .post(m.d.url("/admin/runtime/emergency-stop"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["mode"], "managed", "{v}");
    assert_eq!(v["vram_before_mb"], 3000.0, "{v}");
    assert_eq!(v["vram_after_mb"], 200.0, "{v}");
    let left = gone_within(&m.marker, &groups, Duration::from_secs(2)).await;
    assert!(left.is_empty(), "survivors: {left:?}");
}

/// Verifies: REQ-SVC-001/AC1
#[tokio::test]
async fn busy_runtime_port_fails_start_naming_pid() {
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = holder.local_addr().unwrap().port();
    // the managed rig picks its own port; point it at the held one through a scenario-less start
    let m = common::runtime_rig::start_managed_on_port("", port);
    ready(&m).await;
    let end = Instant::now() + Duration::from_secs(10);
    let me = std::process::id().to_string();
    loop {
        let log = m.d.log();
        if log.contains("RUNTIME_START_FAILED") && log.contains(&format!("pid {me}")) {
            break;
        }
        assert!(
            Instant::now() < end,
            "no RUNTIME_START_FAILED naming pid {me}:\n{log}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        live_with_marker(&m.marker)
            .iter()
            .all(|p| p.pid == m.d.pid())
    );
    drop(holder);
}

/// Verifies: REQ-DMN-007/AC1
#[tokio::test]
async fn runtime_exit_moves_state_to_crashed_without_restart_loop() {
    let m = start_managed(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"crash_after\"\nchunks = 0\n",
        &[],
    );
    ready(&m).await;
    let first = wait_tree(&m).await;
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["runtime"]["health"] == "healthy" {
            break; // the crash request must reach the runtime, not race its start
        }
        assert!(Instant::now() < end, "runtime never healthy: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .header("content-type", "application/json")
        .send()
        .await;
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["daemon_state"] == "CRASHED" {
            break;
        }
        assert!(
            Instant::now() < end,
            "state never CRASHED: {v}\n{}",
            m.d.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    let again: Vec<u32> = live_with_marker(&m.marker)
        .iter()
        .filter(|p| p.pid != m.d.pid() && !first.iter().any(|f| f.pid == p.pid))
        .map(|p| p.pid)
        .collect();
    assert!(
        again.is_empty(),
        "the runtime was restarted on its own: {again:?}"
    );
}

/// Verifies: REQ-RT-016/AC1, REQ-MIG-007/AC1
#[tokio::test]
async fn request_during_runtime_start_waits_for_health() {
    // No GPU at all (like a CI runner): any request that reaches the oracle would be rejected.
    let smi = common::ShortDir::new("ng");
    let bin = smi.0.join("nvidia-smi");
    std::fs::write(&bin, "#!/bin/sh\nexit 9\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", smi.0.display(), std::env::var("PATH").unwrap());
    let scenario = "models_shape = \"legacy\"\n[[models]]\nid = \"A\"\nloaded = true\n";
    let m = start_managed(scenario, &[("PATH", &path), ("FAKE_START_DELAY_MS", "800")]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let r = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    let body = r.text().await.unwrap();
    assert_eq!(
        code, 200,
        "a request during the runtime's start must wait, not fail: {body}"
    );
}

fn admin(m: &Managed) -> reqwest::RequestBuilder {
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    reqwest::Client::new()
        .post(m.d.url("/admin/runtime/stop"))
        .bearer_auth(token.trim().to_string())
}

async fn chat_status(m: &Managed) -> (u16, String) {
    let r = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn wait_healthy(m: &Managed) {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["runtime"]["health"] == "healthy" {
            return;
        }
        assert!(Instant::now() < end, "runtime never healthy: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Verifies: REQ-RT-016/AC1, REQ-SVC-005/AC1
#[tokio::test]
async fn request_after_runtime_stop_fails_fast() {
    let m = start_managed("", &[]);
    ready(&m).await;
    wait_healthy(&m).await;
    assert_eq!(admin(&m).send().await.unwrap().status(), 200);
    let t = Instant::now();
    let (code, body) = tokio::time::timeout(Duration::from_secs(10), chat_status(&m))
        .await
        .expect("a request to a stopped runtime must not hang");
    assert_ne!(code, 200, "{body}");
    assert!(
        t.elapsed() < Duration::from_secs(5),
        "took {:?}",
        t.elapsed()
    );
    let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(
        v["daemon_state"], "READY",
        "a stopped runtime is not READY: {v}"
    );
}

/// Verifies: REQ-DMN-007/AC1
#[tokio::test]
async fn start_failure_after_crash_does_not_stick_in_starting() {
    let m = start_managed(
        "[routes.\"POST /v1/chat/completions\"]\nkind = \"crash_after\"\nchunks = 0\n",
        &[],
    );
    ready(&m).await;
    wait_healthy(&m).await;
    // The runtime dies mid-response, so the body is cut short: only the crash matters here.
    let _ = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .send()
        .await;
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if v["daemon_state"] == "CRASHED" {
            break;
        }
        assert!(Instant::now() < end, "never CRASHED: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let holder = std::net::TcpListener::bind(("127.0.0.1", m.runtime_port)).unwrap();
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .post(m.d.url("/admin/runtime/start"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    assert_ne!(r.status(), 200);
    let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        v["daemon_state"], "CRASHED",
        "a failed start after a crash must not stay STARTING: {v}"
    );
    drop(holder);
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn guard_sigkill_leaves_no_runtime_tree_within_2s() {
    let m = start_managed(WORKER, &[]);
    ready(&m).await;
    let procs = wait_tree_worker(&m).await;
    let groups = runtime_groups(&m, &procs);
    let guard = procs
        .iter()
        .find(|p| cmdline(p.pid).contains("runtime-guard"))
        .expect("guard process");
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(guard.pid as i32).unwrap(),
        rustix::process::Signal::KILL,
    )
    .unwrap();
    let left = gone_within(&m.marker, &groups, Duration::from_secs(2)).await;
    assert!(
        left.is_empty(),
        "router/worker survived the guard: {left:?}"
    );
}

/// Verifies: REQ-RT-016/AC1
#[tokio::test]
async fn health_ignores_proxy_environment() {
    let m = start_managed(
        "",
        &[
            ("HTTP_PROXY", "http://127.0.0.1:9"),
            ("http_proxy", "http://127.0.0.1:9"),
        ],
    );
    ready(&m).await;
    wait_healthy(&m).await;
}

/// Verifies: REQ-SVC-005/AC1
#[tokio::test]
async fn runtime_restarts_after_the_daemon_binary_is_replaced() {
    // `cargo install` replaces the binary while the daemon runs.
    let dir = common::ShortDir::new("bin");
    let copy = dir.0.join("lazyllama");
    std::fs::copy(env!("CARGO_BIN_EXE_lazyllama"), &copy).unwrap();
    let m = common::runtime_rig::start_managed_bin("", copy.clone());
    ready(&m).await;
    wait_healthy(&m).await;
    std::fs::remove_file(&copy).unwrap();
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let r = reqwest::Client::new()
        .post(m.d.url("/admin/runtime/restart"))
        .bearer_auth(token.trim())
        .send()
        .await
        .unwrap();
    let code = r.status();
    assert_eq!(code, 200, "{}\n{}", r.text().await.unwrap(), m.d.log());
    wait_healthy(&m).await;
}

/// Verifies: REQ-RT-003/AC1
///
/// A runtime whose `--help` never answers does not start: the daemon logs RUNTIME_START_FAILED
/// with the probe's reason, spawns no runtime tree, and the probe process (the exact PID that
/// the script recorded) is gone.
#[tokio::test]
async fn hanging_help_probe_fails_the_start_and_leaves_no_process() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let server = dir.path().join("llama-server");
    std::fs::write(
        &server,
        format!(
            "#!/bin/sh\necho $$ >> {}\nexec sleep 3600\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&server, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let m = start_managed_server(&server);
    ready(&m).await;
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let log = m.d.log();
        if log.contains("RUNTIME_START_FAILED") && log.contains("did not answer") {
            break;
        }
        assert!(
            Instant::now() < end,
            "no start failure with the probe reason:\n{log}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let v: serde_json::Value = reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(
        v["daemon_state"], "READY",
        "an unprobed runtime must not look ready: {v}"
    );
    assert!(
        v.to_string().contains("did not answer") || m.d.log().contains("did not answer"),
        "the reason is reported: {v}"
    );
    // no runtime tree: nothing but the daemon carries the router.ini marker
    assert!(
        live_with_marker(&m.marker)
            .iter()
            .all(|p| p.pid == m.d.pid())
    );
    // the probe process that the script recorded is gone (exact PIDs, never by name)
    let pids = std::fs::read_to_string(&pid_file).unwrap();
    assert!(!pids.trim().is_empty(), "the probe never ran");
    for pid in pids.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "probe process {pid} is still alive"
        );
    }
}

/// Verifies: REQ-PROC-008/AC1
///
/// The client leaves while the VRAM is read, before the stop step: the runtime stops anyway.
#[tokio::test]
async fn an_emergency_stop_happens_when_the_client_leaves() {
    let dir = common::ShortDir::new("es");
    let d = dir.0.display();
    let smi = dir.0.join("nvidia-smi");
    std::fs::write(
        &smi,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --query-gpu=memory.used) touch {d}/asked; while [ ! -e {d}/go ]; do sleep 0.05; done; echo 100;;\n\
             --query-gpu=name,memory.total) echo 'Fake GPU, 12288';;\n\
             --query-gpu=memory.total) echo 12288;;\n\
             --query-gpu=memory.used,*) echo '1000, 40, 50.0, 170.0, 5, 3, 30, 1800, 7000';;\n\
             esac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&smi, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{d}:{}", std::env::var("PATH").unwrap());
    let m = start_managed("", &[("PATH", &path)]);
    ready(&m).await;
    let procs = wait_tree(&m).await;
    let groups = runtime_groups(&m, &procs);
    let call = m.d.admin_post("/admin/runtime/emergency-stop", "").await;
    let end = Instant::now() + Duration::from_secs(10);
    while !dir.0.join("asked").exists() {
        assert!(Instant::now() < end, "VRAM never read:\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    call.leave().await;
    std::fs::write(dir.0.join("go"), "").unwrap();
    let left = gone_within(&m.marker, &groups, Duration::from_secs(10)).await;
    assert!(left.is_empty(), "survivors: {left:?}\n{}", m.d.log());
}

/// Verifies: REQ-SVC-001/AC1
///
/// A stop that comes while a restart is still ending the old runtime wins: the restart does not
/// start a new one behind it.
#[tokio::test]
async fn a_stop_that_comes_during_a_restart_wins() {
    let m = start_managed("ignore_sigterm = true\n", &[]);
    ready(&m).await;
    wait_tree(&m).await;
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let post = |verb: &str| {
        reqwest::Client::new()
            .post(m.d.url(&format!("/admin/runtime/{verb}")))
            .bearer_auth(token.trim())
            .send()
    };
    let restart = tokio::spawn(post("restart"));
    let end = Instant::now() + Duration::from_secs(10);
    while !m.d.log().contains("FAKE_SIGTERM_IGNORED") {
        assert!(Instant::now() < end, "no SIGTERM:\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stopped = post("stop").await.unwrap();
    assert_eq!(stopped.status(), 200, "{}", m.d.log());
    let restarted = restart.await.unwrap().unwrap();
    assert!(!restarted.status().is_success(), "{}", m.d.log());
    let left: Vec<_> = live_with_marker(&m.marker)
        .into_iter()
        .filter(|p| p.pid != m.d.pid())
        .collect();
    assert!(left.is_empty(), "the runtime runs after the stop: {left:?}\n{}", m.d.log());
}
