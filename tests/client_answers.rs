#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! An answer of the daemon that cannot be read is an error, never an empty list or "done"; a
//! change whose answer was lost is reported as unknown. The daemon here is a socket that breaks
//! its answers on purpose.
use assert_cmd::Command;
use lazyllama::client::connect;
use lazyllama::daemon::paths::RuntimePaths;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Output;
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
enum Answer {
    /// Headers that promise more body than comes, then the connection closes.
    Cut,
    /// The same, and the connection stays open.
    Stall,
    /// The connection closes with no answer at all.
    Closed,
    /// A whole 200 answer that is not JSON.
    NotJson,
}

fn session() -> String {
    json!({
        "host": { "cpu_name": "c", "cpu_cores": 1, "ram_total_gb": 1.0, "gpu_name": "g",
                  "vram_total_gb": 1.0, "has_nvidia": false },
        "settings": { "host": "127.0.0.1", "port": 1, "service_name": "s", "default_ngl": 0,
                      "default_ctx": 0, "router_ini": null, "term_grace_ms": 1,
                      "control_port": 1 },
        "recent_logs": [],
    })
    .to_string()
}

fn whole(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
}

fn serve(mut c: UnixStream, answer: Answer) {
    let mut seen = Vec::new();
    let mut buf = [0u8; 4096];
    while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
        match c.read(&mut buf) {
            Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
            _ => return,
        }
    }
    let cut = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n[";
    // ignored throughout: the client may be gone, and the test judges what it printed
    if seen.starts_with(b"GET /admin/session ") {
        let _ = c.write_all(whole(&session()).as_bytes());
        return;
    }
    match answer {
        Answer::Cut => {
            let _ = c.write_all(cut.as_bytes());
        }
        Answer::Stall => {
            let _ = c.write_all(cut.as_bytes());
            std::thread::sleep(Duration::from_secs(60));
        }
        Answer::Closed => {}
        Answer::NotJson => {
            let _ = c.write_all(whole("oops").as_bytes());
        }
    }
}

/// Run the CLI against a daemon that answers everything but the session with `answer`.
fn cli(answer: Answer, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lazyllama")).unwrap();
    let listener = UnixListener::bind(dir.path().join("lazyllama/lazyllama.sock")).unwrap();
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            std::thread::spawn(move || serve(c, answer));
        }
    });
    let cfg = dir.path().join("config.toml");
    std::fs::write(&cfg, "control_port = 1\n").unwrap();
    Command::cargo_bin("lazyllama")
        .unwrap()
        .env("HOME", dir.path())
        .env("XDG_RUNTIME_DIR", dir.path())
        .env_remove("XDG_CONFIG_HOME")
        .args(args)
        .arg("--config")
        .arg(&cfg)
        .timeout(Duration::from_secs(40))
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Verifies: REQ-CLI-003/AC1
#[test]
fn a_read_whose_body_cannot_be_read_is_an_error_not_an_empty_list() {
    for answer in [Answer::Cut, Answer::NotJson] {
        let o = cli(answer, &["runtime", "list"]);
        let err = text(&o.stderr);
        assert_eq!(o.status.code(), Some(1), "{answer:?}: {err}");
        assert_eq!(text(&o.stdout), "", "{answer:?}");
        assert!(err.contains("could not be read"), "{answer:?}: {err}");
        assert!(!err.contains("result is unknown"), "a read: {err}");

        let o = cli(answer, &["--json", "runtime", "list"]);
        assert_eq!(o.status.code(), Some(1), "{answer:?}");
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(v["error"], "ERROR", "{v}");
    }
}

/// Verifies: REQ-CLI-003/AC1
#[test]
fn a_read_whose_body_stalls_is_not_answered_in_time() {
    let o = cli(Answer::Stall, &["runtime", "list"]);
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert_eq!(text(&o.stdout), "OFFLINE\n");
    assert!(err.contains("did not answer within 10 s"), "{err}");
}

/// Verifies: REQ-CLI-003/AC1
#[test]
fn a_change_whose_answer_was_lost_is_unknown_and_names_how_to_look() {
    for answer in [Answer::Cut, Answer::Closed, Answer::NotJson] {
        for (args, look) in [
            (&["config", "reload"][..], "`lazyllama status`"),
            (&["service", "start"][..], "`lazyllama status`"),
        ] {
            let o = cli(answer, args);
            let err = text(&o.stderr);
            assert_eq!(o.status.code(), Some(1), "{answer:?} {args:?}: {err}");
            assert_eq!(text(&o.stdout), "", "{answer:?} {args:?}");
            assert!(err.contains("the result is unknown"), "{answer:?}: {err}");
            assert!(err.contains(look), "{answer:?}: {err}");
        }
    }
}

/// Verifies: REQ-CLI-003/AC1
///
/// `lazyllama status` does not show every change: each lost answer says where its own change
/// can be seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_change_names_where_that_change_is_seen() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lazyllama")).unwrap();
    let paths = RuntimePaths {
        dir: dir.path().join("lazyllama"),
        socket: dir.path().join("lazyllama/lazyllama.sock"),
        token: dir.path().join("lazyllama/admin.token"),
        lock: dir.path().join("lazyllama/daemon.lock"),
    };
    let listener = UnixListener::bind(&paths.socket).unwrap();
    std::thread::spawn(move || {
        for c in listener.incoming().flatten() {
            std::thread::spawn(move || serve(c, Answer::Closed));
        }
    });
    let (client, _) = connect(Some(&paths), 1).await.unwrap();
    for (path, look) in [
        (
            "/admin/profile/fast/params",
            "`lazyllama profile show fast` shows the state",
        ),
        (
            "/admin/profile/a%20b/params",
            "`lazyllama profile show <id>` shows the state",
        ),
        ("/admin/runtime/validate", "a new file in `validation/`"),
        (
            "/admin/hotswap",
            "`lazyllama status` shows the model under `resident` once it is loaded",
        ),
        (
            "/admin/hotswap",
            "may still be in progress, so do not send it again at once",
        ),
        (
            "/admin/crash-dump",
            "`lazyllama_crash_<time>.txt` in `crash/` under `storage.data_dir`",
        ),
        ("/admin/runtime/use", "`lazyllama status` shows the state"),
    ] {
        let e = client.post(path, &json!({})).await.unwrap_err().to_string();
        assert!(e.contains("the result is unknown"), "{path}: {e}");
        assert!(e.contains(look), "{path}: {e}");
    }
}
