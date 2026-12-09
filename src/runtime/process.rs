//! Starting the runtime guard from one long-lived OS thread.
//!
//! Trap: `PR_SET_PDEATHSIG` fires when the *thread* that forked the child exits, not the
//! process. Tokio's blocking-pool threads exit after an idle keep-alive, which would kill a
//! healthy runtime at random. Every guard is forked from `runtime-spawner`, which lives as long
//! as the daemon.
use std::io;
use std::process::{Child, Command};
use tokio::sync::oneshot;

type Job = (Command, oneshot::Sender<io::Result<Child>>);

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
                    // ignored: the requester gave up waiting; the child (if any) is dropped and
                    // its guard ends with the daemon through PDEATHSIG
                    let _ = reply.send(spawn_with_pdeathsig(&mut cmd));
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
        rx.await
            .map_err(|_| io::Error::other("runtime-spawner dropped the request"))?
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
