//! The guard's parent-death signal is tied to the daemon *thread* that started it. On a daemon
//! SIGKILL that thread can die first, so the guard gets SIGTERM while `getppid()` still names the
//! (dying) daemon. The guard must not then wait the whole grace period on a runtime that ignores
//! SIGTERM: once the daemon is gone it kills the runtime at once (found by the G3 falsifier).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn alive(pid: i32) -> bool {
    // A zombie no longer holds memory; count it as gone.
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => !matches!(
            s.rsplit(") ").next().and_then(|r| r.chars().next()),
            Some('Z' | 'X')
        ),
        Err(_) => false,
    }
}

/// A python parent whose spawning thread exits (sending the guard SIGTERM) 1 s before the whole
/// process exits; the runtime ignores SIGTERM.
const PARENT: &str = r#"
import ctypes, os, subprocess, sys, threading, time
guard, marker = sys.argv[1], sys.argv[2]
libc = ctypes.CDLL(None, use_errno=True)
def start():
    subprocess.Popen([guard, "runtime-guard", "--parent", str(os.getpid()), "--term-grace-ms", "5000",
                      "--", "sh", "-c", 'trap "" TERM; echo $$ > ' + marker + '; exec sleep 60'],
                     preexec_fn=lambda: libc.prctl(1, 15, 0, 0, 0))
    time.sleep(1.0)
t = threading.Thread(target=start); t.start(); t.join()
time.sleep(1.0)
os._exit(0)
"#;

/// Verifies: REQ-SVC-002/AC1
#[test]
fn guard_kills_runtime_when_daemon_dies_after_its_spawning_thread() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("runtime.pid");
    let status = Command::new("python3")
        .args(["-c", PARENT, env!("CARGO_BIN_EXE_saltnitor")])
        .arg(&marker)
        .status()
        .expect("python3");
    assert!(status.success());
    let parent_gone = Instant::now();
    let pid = read_pid(&marker);
    while alive(pid) && parent_gone.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = parent_gone.elapsed();
    if alive(pid) {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    assert!(
        took < Duration::from_millis(1500),
        "runtime lived {took:?} after the daemon was gone (limit 2 s from the daemon's death)"
    );
}

fn read_pid(p: &Path) -> i32 {
    let s = std::fs::read_to_string(p).expect("the runtime wrote its pid");
    s.trim().parse().unwrap()
}
