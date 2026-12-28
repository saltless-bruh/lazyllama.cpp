#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! Another process on the runtime's port never gets the upstream key or a request.
mod common;

use common::ShortDir;
use common::runtime_rig::{Managed, cmdline, fake_nvidia_smi, live_with_marker, start_managed};
use fake_llama_server::{CrashMode, ModelsShape, Recorder, Scenario, serve_on};
use serde_json::Value;
use std::time::{Duration, Instant};

async fn until(m: &Managed, what: &str, mut done: impl AsyncFnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done().await {
        assert!(Instant::now() < end, "never: {what}\n{}", m.d.log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A server that is not the daemon's runtime, on the runtime's port. It answers as a router
/// would and records what it is sent.
async fn squat(port: u16) -> Recorder {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("the port is free for the squatter");
    let scenario = Scenario {
        models_shape: ModelsShape::Legacy,
        ..Scenario::default()
    }
    .with_model("A", true);
    let recorder = Recorder::default();
    tokio::spawn(serve_on(
        listener,
        scenario,
        recorder.clone(),
        CrashMode::DropConnection,
    ));
    recorder
}

fn keyed(r: &Recorder) -> Vec<Value> {
    r.events()
        .into_iter()
        .filter(|e| e["has_authorization"] == true)
        .collect()
}

fn chats(r: &Recorder) -> usize {
    let events = r.events();
    events
        .iter()
        .filter(|e| e["path"] == "/v1/chat/completions")
        .count()
}

async fn status(m: &Managed) -> Value {
    reqwest::get(m.d.url("/v1/status"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn chat(m: &Managed) -> u16 {
    reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// The port is taken after the daemon found it free and before the runtime binds it: the
/// squatter's answer to `/health` is not taken for the runtime's, and the start fails.
#[tokio::test]
async fn a_squatter_that_takes_the_port_before_the_runtime_binds_gets_no_key() {
    let m = start_managed("no_listen = true\n", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    let record = std::path::Path::new(&m.marker).with_file_name("fake-llama-server.record.jsonl");
    until(&m, "the runtime runs", async || {
        std::fs::read_to_string(&record)
            .unwrap()
            .contains("\"kind\":\"argv\"")
    })
    .await;
    let squatter = squat(m.runtime_port).await;
    until(&m, "the daemon has judged the listener", async || {
        m.d.log().contains("RUNTIME_START_FAILED")
            || status(&m).await["runtime"]["health"] == "healthy"
    })
    .await;
    assert!(chat(&m).await >= 500, "a request was served: {}", m.d.log());
    assert_eq!(keyed(&squatter), Vec::<Value>::new(), "{}", m.d.log());
    assert_eq!(chats(&squatter), 0, "a request reached the squatter");
    let log = m.d.log();
    let me = format!("pid {}", std::process::id());
    assert!(
        log.contains("RUNTIME_START_FAILED: port") && log.contains(&me),
        "{log}"
    );
    assert_ne!(status(&m).await["daemon_state"], "READY");
    // the runtime that could not have the port is ended: only the daemon is left
    until(&m, "the runtime tree is ended", async || {
        live_with_marker(&m.marker)
            .iter()
            .all(|p| p.pid == m.d.pid())
    })
    .await;
}

/// After a deliberate stop the port is anyone's: nothing the daemon does by itself or for a
/// client sends the key there.
#[tokio::test]
async fn a_squatter_on_the_port_of_a_stopped_runtime_gets_no_key() {
    let m = start_managed("", &[]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(&m, "the runtime is healthy", async || {
        status(&m).await["runtime"]["health"] == "healthy"
    })
    .await;
    let token = std::fs::read_to_string(m.d.runtime_dir().join("lazyllama/admin.token")).unwrap();
    let admin = |path: &str, body: &'static str| {
        reqwest::Client::new()
            .post(m.d.url(path))
            .bearer_auth(token.trim())
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    let stopped = admin("/admin/runtime/stop", "").await.unwrap();
    assert_eq!(stopped.status(), 200);
    let squatter = squat(m.runtime_port).await;
    assert!(chat(&m).await >= 500);
    status(&m).await;
    admin("/admin/hotswap", r#"{"model":"A","use_key":true}"#)
        .await
        .unwrap();
    // the model list is polled every 5 s: one full period, so that a poll has had its turn
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(keyed(&squatter), Vec::<Value>::new(), "{}", m.d.log());
    assert_eq!(chats(&squatter), 0, "a request reached the squatter");
}

/// An `ss` that a test can hold (`hold`: the health probe's lookup says `held` and waits), make
/// fail (`fail`) or name another process (`foreign`); it counts the
/// lookups that failed, by their first argument. Else it is the host's own.
fn switchable_ss() -> (ShortDir, String) {
    let dir = fake_nvidia_smi(&[1000]);
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("ss"))
        .find(|p| p.is_file())
        .expect("`ss` is installed");
    let d = dir.0.display();
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = -ltnpH ] && [ -e {d}/hold ]; then\n\
         touch {d}/held; while [ -e {d}/hold ]; do sleep 0.05; done\nfi\n\
         if [ -e {d}/fail ]; then echo \"$1\" >> {d}/failed; exit 1; fi\n\
         if [ -e {d}/foreign ]; then\n\
         echo \"LISTEN 0 9 127.0.0.1:${{2##*:}} 0.0.0.0:* users:((\\\"x\\\",pid=1,fd=3))\"; exit 0\nfi\n\
         exec {} \"$@\"\n",
        real.display()
    );
    let bin = dir.0.join("ss");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{d}:{}", std::env::var("PATH").unwrap());
    (dir, path)
}

fn recorded_chats(m: &Managed) -> usize {
    std::fs::read_to_string(
        std::path::Path::new(&m.marker).with_file_name("fake-llama-server.record.jsonl"),
    )
    .unwrap()
    .lines()
    .filter(|l| l.contains("/v1/chat/completions"))
    .count()
}

async fn healthy(m: &Managed) -> bool {
    status(m).await["runtime"]["health"] == "healthy"
}

/// Ownership is judged for as long as the key is sent: when it can no longer be told, the
/// runtime is sent nothing until it can.
#[tokio::test]
async fn a_runtime_whose_ownership_can_no_longer_be_told_gets_no_request() {
    let (dir, path) = switchable_ss();
    let m = start_managed("", &[("PATH", &path)]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(&m, "the runtime is healthy", async || healthy(&m).await).await;
    std::fs::write(dir.0.join("fail"), "").unwrap();
    // the third lookup has begun: two have been judged
    until(&m, "three lookups have failed", async || {
        // only the health probe's lookups (`-ltnpH`): the port audit runs `ss` on the port too
        std::fs::read_to_string(dir.0.join("failed"))
            .is_ok_and(|t| t.lines().filter(|l| *l == "-ltnpH").count() >= 3)
    })
    .await;
    let before = recorded_chats(&m);
    let answer = reqwest::Client::new()
        .post(m.d.url("/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(r#"{"model":"A","messages":[{"role":"user","content":"x"}]}"#)
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    assert!(
        answer.is_err(),
        "a request was answered: {answer:?}\n{}",
        m.d.log()
    );
    assert_eq!(recorded_chats(&m), before, "{}", m.d.log());
    let log = m.d.log();
    let said = log.matches("`ss` failed").count();
    assert_eq!(said, 1, "once per change, not on each probe:\n{log}");
    std::fs::remove_file(dir.0.join("fail")).unwrap();
    until(&m, "the runtime is healthy again", async || {
        healthy(&m).await
    })
    .await;
    assert_eq!(chat(&m).await, 200, "{}", m.d.log());
}

/// A runtime that fails `/health` is judged too: a port that is another's ends it.
#[tokio::test]
async fn an_unhealthy_runtime_that_lost_its_port_is_ended() {
    let (dir, path) = switchable_ss();
    let m = start_managed("", &[("PATH", &path)]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(&m, "the runtime is healthy", async || healthy(&m).await).await;
    let runtime = live_with_marker(&m.marker)
        .into_iter()
        .find(|p| p.pid != m.d.pid() && !cmdline(p.pid).contains("runtime-guard"))
        .expect("the runtime runs");
    std::fs::write(dir.0.join("foreign"), "").unwrap();
    // exact PID of this test's own runtime: `/health` stops answering
    let pid = rustix::process::Pid::from_raw(runtime.pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::STOP).unwrap();
    until(&m, "the runtime is ended", async || {
        m.d.log().contains("RUNTIME_START_FAILED") && m.d.log().contains("pid 1,")
    })
    .await;
    until(&m, "the runtime tree is ended", async || {
        live_with_marker(&m.marker)
            .iter()
            .all(|p| p.pid == m.d.pid())
    })
    .await;
}

/// Verifies: REQ-RT-016/AC1
///
/// The runtime ends while the lookup of who has its port is under way: what the monitor then
/// finds is of a runtime that is gone, and changes nothing. The port is anyone's now.
#[tokio::test]
async fn a_monitor_that_is_behind_a_crash_changes_nothing() {
    let (dir, path) = switchable_ss();
    let m = start_managed("", &[("PATH", &path)]);
    assert_eq!(m.d.wait_healthz(Duration::from_secs(10)).await, 200);
    until(&m, "the runtime is healthy", async || healthy(&m).await).await;
    let runtime = live_with_marker(&m.marker)
        .into_iter()
        .find(|p| p.pid != m.d.pid() && !cmdline(p.pid).contains("runtime-guard"))
        .expect("the runtime runs");
    std::fs::write(dir.0.join("hold"), "").unwrap();
    until(&m, "the lookup is held", async || {
        dir.0.join("held").exists()
    })
    .await;
    // exact PID of this test's own runtime
    let pid = rustix::process::Pid::from_raw(runtime.pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
    let exited = async || {
        let health = status(&m).await["runtime"]["health"].clone();
        health.as_str().is_some_and(|h| h.starts_with("exited"))
    };
    until(&m, "the exit is recorded", exited).await;
    // the port is still free when the lookup goes on: it names nobody, not another owner
    std::fs::remove_file(dir.0.join("hold")).unwrap();
    // nothing says that the monitor has ended: what it would write, it writes within this time
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        assert!(
            exited().await,
            "written after the exit: {}",
            status(&m).await["runtime"]
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status(&m).await["daemon_state"], "CRASHED");
    let squatter = squat(m.runtime_port).await;
    assert!(chat(&m).await >= 500, "{}", m.d.log());
    assert_eq!(keyed(&squatter), Vec::<Value>::new(), "{}", m.d.log());
    assert_eq!(chats(&squatter), 0, "a request reached the squatter");
}
