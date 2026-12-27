//! `lazyllama runtime-guard` (hidden): owns the runtime's process tree for the daemon.
//!
//! The `llama-server` router forks one worker per loaded model, and the worker holds the VRAM.
//! `PR_SET_PDEATHSIG` on the router alone would leave the worker running when the daemon dies.
//! So the daemon starts this guard (with `PR_SET_PDEATHSIG = SIGTERM`); the guard is a child
//! subreaper, starts the router in a new process group, and on SIGTERM ends the whole tree.
//!
//! - Daemon gone (our parent changed): SIGKILL the group at once (REQ-SVC-002: ≤ 2 s).
//! - Daemon asked (parent unchanged): SIGTERM the group, SIGKILL after the grace period.
//!
//! Then every remaining descendant (found under the guard in `/proc`) is killed by PID and reaped.
use rustix::process::{Pid, Signal, getpid, getppid, kill_process, kill_process_group};
use std::io::Write;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

/// The line the guard prints with the runtime's process group, so the daemon can end the group
/// itself if the guard is killed. It goes to the guard's stdout, which carries nothing else: the
/// runtime writes both of its streams to the guard's stderr, so its output cannot name a group.
pub const GROUP_LINE: &str = "runtime-guard: group ";

/// How often the guard checks the router while it waits for a graceful exit.
const POLL_MS: u64 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardArgs {
    pub parent: u32,
    pub term_grace_ms: u64,
    pub program: String,
    pub args: Vec<String>,
}

/// `--parent <pid> --term-grace-ms <ms> -- <program> <args…>`.
pub fn parse(argv: &[String]) -> Result<GuardArgs, String> {
    let sep = argv
        .iter()
        .position(|a| a == "--")
        .ok_or("runtime-guard: missing `--` before the program")?;
    let (opts, rest) = (&argv[..sep], &argv[sep + 1..]);
    let value = |name: &str| -> Result<u64, String> {
        let i = opts
            .iter()
            .position(|a| a == name)
            .ok_or(format!("runtime-guard: missing {name}"))?;
        opts.get(i + 1)
            .and_then(|v| v.parse().ok())
            .ok_or(format!("runtime-guard: bad value for {name}"))
    };
    let program = rest.first().ok_or("runtime-guard: no program")?.clone();
    Ok(GuardArgs {
        parent: u32::try_from(value("--parent")?).map_err(|e| e.to_string())?,
        term_grace_ms: value("--term-grace-ms")?,
        program,
        args: rest[1..].to_vec(),
    })
}

/// Run the guard until the router exits or a SIGTERM arrives. Returns the process exit code.
pub async fn run(a: GuardArgs) -> i32 {
    if let Err(e) = rustix::process::set_child_subreaper(Some(getpid())) {
        eprintln!("runtime-guard: cannot become a subreaper: {e}");
        return 1;
    }
    if getppid().map(|p| p.as_raw_nonzero().get() as u32) != Some(a.parent) {
        return 1; // the daemon died before we were ready: start nothing
    }
    supervise(a).await
}

async fn supervise(a: GuardArgs) -> i32 {
    use std::os::unix::process::CommandExt;
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("runtime-guard: {e}");
            return 1;
        }
    };
    let mut cmd = std::process::Command::new(&a.program);
    cmd.args(&a.args).process_group(0);
    match std::io::stderr().as_fd().try_clone_to_owned() {
        Ok(log) => cmd.stdout(log),
        Err(e) => {
            eprintln!("runtime-guard: cannot give the runtime its output: {e}");
            return 1;
        }
    };
    // SAFETY: runs in the child between fork and exec and only makes the prctl syscall
    // (async-signal-safe). The guard forks from its main thread, which lives as long as it.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::set_parent_process_death_signal(Some(Signal::KILL))
                .map_err(std::io::Error::from)
        });
    }
    let mut child = match tokio::process::Command::from(cmd).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("runtime-guard: cannot start {}: {e}", a.program);
            return 127;
        }
    };
    let Some(group) = child.id().and_then(|id| Pid::from_raw(id as i32)) else {
        return 1;
    };
    // ignored: a daemon that no longer reads cannot act on the group; the guard still ends it
    let _ = writeln!(std::io::stdout(), "{GROUP_LINE}{}", group.as_raw_nonzero());
    let code = tokio::select! {
        status = child.wait() => {
            eprintln!("runtime-guard: runtime exited: {}", status.map(|s| s.to_string()).unwrap_or_else(|e| e.to_string()));
            2
        }
        _ = term.recv() => {
            if parent_alive(a.parent) {
                let _ = kill_process_group(group, Signal::TERM);
                graceful_wait(&mut child, a.parent, Duration::from_millis(a.term_grace_ms)).await;
                let _ = kill_process_group(group, Signal::KILL);
            } else {
                let _ = kill_process_group(group, Signal::KILL);
            }
            0
        }
    };
    let _ = kill_process_group(group, Signal::KILL);
    sweep(Duration::from_millis(a.term_grace_ms));
    code
}

/// Whether the daemon still runs: it is our parent and has not begun to exit.
///
/// The parent-death signal follows the daemon *thread* that started us. On a daemon SIGKILL that
/// thread can die first; we are then re-parented to a sibling thread, so `getppid()` still names
/// the daemon for a few milliseconds while it exits.
fn parent_alive(parent: u32) -> bool {
    getppid().map(|p| p.as_raw_nonzero().get() as u32) == Some(parent)
}

/// Wait up to `grace` for the router to exit after SIGTERM, but stop waiting as soon as the
/// daemon is gone: a crash must still end the tree within REQ-SVC-002's 2 s.
async fn graceful_wait(child: &mut tokio::process::Child, parent: u32, grace: Duration) {
    let end = Instant::now() + grace;
    while Instant::now() < end && parent_alive(parent) {
        let tick =
            Duration::from_millis(POLL_MS).min(end.saturating_duration_since(Instant::now()));
        if tokio::time::timeout(tick, child.wait()).await.is_ok() {
            return;
        }
    }
}

/// SIGKILL every descendant still alive (orphans are re-parented to us) and reap them all.
fn sweep(budget: Duration) {
    let me = getpid().as_raw_nonzero().get() as u32;
    let end = Instant::now() + budget;
    loop {
        let left = descendants(me);
        for pid in &left {
            if let Some(p) = Pid::from_raw(*pid as i32) {
                let _ = kill_process(p, Signal::KILL);
            }
        }
        reap();
        if left.is_empty() || Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(POLL_MS));
    }
}

fn reap() {
    use rustix::process::{WaitOptions, wait};
    while let Ok(Some(_)) = wait(WaitOptions::NOHANG) {}
}

/// Live descendants of `root`, from `/proc/*/stat` parent links (zombies excluded).
fn descendants(root: u32) -> Vec<u32> {
    let table: Vec<(u32, u32, bool)> = std::fs::read_dir("/proc")
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
                .filter_map(|pid| {
                    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                    let mut f = text.rsplit_once(") ")?.1.split(' ');
                    let state = f.next()?;
                    let ppid = f.next()?.parse().ok()?;
                    Some((pid, ppid, state == "Z"))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut frontier = vec![root];
    while let Some(p) = frontier.pop() {
        for (pid, ppid, zombie) in &table {
            if *ppid == p {
                frontier.push(*pid);
                if !zombie {
                    out.push(*pid);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parses_guard_arguments() {
        let a = parse(&s(&[
            "--parent",
            "42",
            "--term-grace-ms",
            "5000",
            "--",
            "/bin/llama-server",
            "--port",
            "1",
        ]))
        .unwrap();
        assert_eq!(a.parent, 42);
        assert_eq!(a.term_grace_ms, 5000);
        assert_eq!(a.program, "/bin/llama-server");
        assert_eq!(a.args, s(&["--port", "1"]));
        assert!(parse(&s(&["--parent", "1", "--", "x"])).is_err());
        assert!(parse(&s(&["--parent", "1", "--term-grace-ms", "1"])).is_err());
    }

    #[test]
    fn descendants_of_this_process_include_a_spawned_child() {
        let mut c = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let me = std::process::id();
        assert!(descendants(me).contains(&c.id()));
        c.kill().unwrap();
        c.wait().unwrap();
    }
}
