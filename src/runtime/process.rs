//! Starting the runtime guard from one long-lived OS thread.
//!
//! Trap: `PR_SET_PDEATHSIG` fires when the *thread* that forked the child exits, not the
//! process. Tokio's blocking-pool threads exit after an idle keep-alive, which would kill a
//! healthy runtime at random. Every guard is forked from `runtime-spawner`, which lives as long
//! as the daemon.
use std::io;
use std::process::{Child, Command};
use tokio::sync::oneshot;

type Job = (Command, oneshot::Sender<io::Result<Unclaimed>>);

/// A child that nobody has taken over yet. Dropped, because the requester gave up before or
/// after the reply was sent, it is told to end (a guard then ends its whole tree) and reaped.
struct Unclaimed(Option<Child>);

impl Drop for Unclaimed {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
            // ignored: it has ended already; the exact PID is ours until it is reaped (INV-09)
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
        // ignored: without a thread to wait in, the child stays a zombie until the daemon exits
        let _ = std::thread::Builder::new()
            .name("runtime-reaper".into())
            .spawn(move || child.wait());
    }
}

#[derive(Clone)]
pub struct Spawner {
    tx: std::sync::mpsc::Sender<Job>,
}

impl Spawner {
    pub fn start() -> io::Result<Spawner> {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("runtime-spawner".into())
            .spawn(move || {
                while let Ok((mut cmd, reply)) = rx.recv() {
                    let child = spawn_with_pdeathsig(&mut cmd).map(|c| Unclaimed(Some(c)));
                    // ignored: the requester gave up waiting; `Unclaimed` ends the child
                    let _ = reply.send(child);
                }
            })?;
        Ok(Spawner { tx })
    }

    /// Fork `cmd` on the spawner thread with `PR_SET_PDEATHSIG = SIGTERM`.
    pub async fn spawn(&self, cmd: Command) -> io::Result<Child> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send((cmd, reply))
            .map_err(|_| io::Error::other("runtime-spawner thread is gone"))?;
        let mut child = rx
            .await
            .map_err(|_| io::Error::other("runtime-spawner dropped the request"))??;
        child
            .0
            .take()
            .ok_or_else(|| io::Error::other("runtime-spawner sent no child"))
    }
}

fn spawn_with_pdeathsig(cmd: &mut Command) -> io::Result<Child> {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs in the child between fork and exec and only makes the prctl
    // syscall (async-signal-safe); it touches no locks, allocations or shared state.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM))
                .map_err(io::Error::from)
        });
    }
    cmd.spawn()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use std::task::{Context, Waker};
    use std::time::{Duration, Instant};

    /// Live children of this process whose command line ends with `marker`.
    fn running(marker: &str) -> Vec<u32> {
        crate::process::tree_of(std::process::id())
            .into_iter()
            .filter(|p| {
                std::fs::read(format!("/proc/{p}/cmdline"))
                    .is_ok_and(|c| c.ends_with(format!("{marker}\0").as_bytes()))
            })
            .collect()
    }

    /// Verifies: REQ-SVC-002/AC1
    #[test]
    fn an_unclaimed_child_is_ended_and_reaped() {
        let child = Command::new("sleep").arg("30").spawn().unwrap();
        let proc_dir = format!("/proc/{}", child.id());
        drop(Unclaimed(Some(child)));
        let end = Instant::now() + Duration::from_secs(10);
        while std::path::Path::new(&proc_dir).exists() {
            assert!(Instant::now() < end, "not reaped: {proc_dir}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Verifies: REQ-SVC-002/AC1
    #[tokio::test]
    async fn a_requester_that_gives_up_leaves_no_child() {
        let spawner = Spawner::start().unwrap();
        let marker = format!("30.{}", std::process::id());
        let mut cmd = Command::new("sleep");
        cmd.arg(&marker);
        {
            let mut request = std::pin::pin!(spawner.spawn(cmd));
            // one poll sends the job; then the requester is gone
            let polled = request
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            assert!(polled.is_pending());
        }
        // the spawner serves one job at a time: the first one is done when this one is
        let mut next = spawner.spawn(Command::new("true")).await.unwrap();
        next.wait().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !running(&marker).is_empty() && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left = running(&marker);
        for pid in &left {
            // the exact PID that this test caused to start
            let pid = rustix::process::Pid::from_raw(*pid as i32).unwrap();
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
        assert!(
            left.is_empty(),
            "the child of a gone requester runs: {left:?}"
        );
    }
}
