//! The runtime's output never names the process group that the daemon kills (INV-09): only the
//! guard's own channel does, and the runtime does not hold it.
#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod common;

use common::runtime_rig::{cmdline, live_in_group, proc_stat, start_managed_server};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

/// Kills the harmless group that the test made, whichever way the test ends.
struct Victim(std::process::Child);

impl Drop for Victim {
    fn drop(&mut self) {
        // ignored: it has ended already
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A runtime that, once the gate file exists, prints the guard's group line with `victim` as the
/// number on both of its streams. It keeps a child of its own in its group.
fn forging_runtime(dir: &std::path::Path, victim: u32) -> std::path::PathBuf {
    let fixtures = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/runtimes/fake-a"
    );
    let d = dir.display();
    let server = dir.join("llama-server");
    std::fs::write(
        &server,
        format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *--help*) exec cat {fixtures}/help.txt;;\n\
             *--version*) exec cat {fixtures}/version.txt;;\n\
             esac\n\
             sleep 60 &\n\
             echo $$ > {d}/pid.new && mv {d}/pid.new {d}/pid\n\
             while [ ! -e {d}/gate ]; do sleep 0.05; done\n\
             echo 'runtime-guard: group {victim}'\n\
             echo 'runtime-guard: group {victim}' >&2\n\
             wait\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    server
}

/// Verifies: REQ-SVC-002/AC1
///
/// The guard is killed after the runtime printed a forged group line. The daemon still ends the
/// runtime's real group, and the group that the line named lives on.
#[tokio::test]
async fn a_group_line_printed_by_the_runtime_does_not_name_the_group_to_kill() {
    let dir = tempfile::tempdir().unwrap();
    let mut victim = Victim(
        std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let forged = format!("runtime-guard: group {}", victim.0.id());
    let m = start_managed_server(&forging_runtime(dir.path(), victim.0.id()));
    let pid_file = dir.path().join("pid");
    until("the runtime starts", || pid_file.exists()).await;
    let runtime: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let real = format!("runtime-guard: group {runtime}\n");
    until("the guard's line is read", || m.d.log().contains(&real)).await;
    std::fs::write(dir.path().join("gate"), "").unwrap();
    until("both forged lines are read", || {
        m.d.log().matches(&forged).count() >= 2
    })
    .await;
    let guard = proc_stat(runtime).unwrap().ppid;
    assert!(
        cmdline(guard).contains("runtime-guard"),
        "{}",
        cmdline(guard)
    );
    assert!(live_in_group(runtime).len() >= 2, "no child of the runtime");

    rustix::process::kill_process(
        rustix::process::Pid::from_raw(guard as i32).unwrap(),
        rustix::process::Signal::KILL,
    )
    .unwrap();
    // logged after the daemon has sent its group signal
    until("the daemon sees the guard end", || {
        m.d.log().contains("exited on its own")
    })
    .await;
    until("a group is killed", || {
        live_in_group(runtime).is_empty() || victim.0.try_wait().unwrap().is_some()
    })
    .await;
    let spared = victim.0.try_wait().unwrap().is_none();
    let orphans = live_in_group(runtime);
    for p in &orphans {
        // ignored: it ended meanwhile. Exact PIDs of the group that this test's runtime made.
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(p.pid as i32).unwrap(),
            rustix::process::Signal::KILL,
        );
    }
    assert!(
        spared,
        "the daemon killed the group named by the runtime's output"
    );
    assert!(
        orphans.is_empty(),
        "the runtime's group survived: {orphans:?}"
    );
}

// ---------------------------------------------------------------- when the daemon signals

use lazyllama::runtime::backend::Backend;
use lazyllama::runtime::env::EffectiveEnv;
use lazyllama::runtime::launch::LaunchSpec;
use lazyllama::runtime::llama_cpp::LlamaCpp;
use lazyllama::runtime::process::Spawner;

/// A process of this test in a group of its own, by its exact PID.
struct Member(i32);

impl Member {
    fn alive(&self) -> bool {
        std::fs::read_to_string(format!("/proc/{}/stat", self.0))
            .is_ok_and(|s| !s.rsplit_once(") ").is_some_and(|(_, t)| t.starts_with('Z')))
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        if let Some(p) = rustix::process::Pid::from_raw(self.0).filter(|_| self.alive()) {
            // ignored: it has ended meanwhile
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
    }
}

/// Run a stand-in guard that names the group of a process it left running and then does `end`.
/// Returns that process once the daemon's side has seen the guard end.
async fn guard_that_ends(end: &str) -> Member {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("member");
    let guard = dir.path().join("guard");
    std::fs::write(
        &guard,
        format!(
            "#!/bin/sh\nsetsid sleep 60 >/dev/null 2>&1 &\necho $! > {p}\n\
             echo \"runtime-guard: group $!\"\nsleep 0.5\n{end}\n",
            p = pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&guard, std::fs::Permissions::from_mode(0o755)).unwrap();
    let backend = LlamaCpp::new("r", "unused".into(), guard, Spawner::start().unwrap(), 200);
    let spec = LaunchSpec {
        argv: vec![],
        env: EffectiveEnv::default(),
        port: 1,
        log_tag: "r".into(),
        on_line: std::sync::Arc::new(|_, _| {}),
    };
    // the backend outlives the guard: its spawner thread ending would signal the guard
    let backend = backend.unwrap();
    let running = backend.start(&spec).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), running.wait_exit())
        .await
        .expect("the guard ends");
    Member(
        std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    )
}

/// A guard that ends by its own exit has ended its tree itself: the group number may be another
/// group's by now, so nothing is sent to it (INV-09).
#[tokio::test]
async fn a_guard_that_ends_normally_gets_no_signal_after_it() {
    for code in [0, 2] {
        let member = guard_that_ends(&format!("exit {code}")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(member.alive(), "signalled after exit {code}");
    }
}

/// Verifies: REQ-SVC-002/AC1
#[tokio::test]
async fn the_group_of_a_guard_that_did_not_end_normally_is_killed() {
    for end in ["kill -KILL $$", "exit 101"] {
        let member = guard_that_ends(end).await;
        until("the group is killed", || !member.alive()).await;
    }
}
