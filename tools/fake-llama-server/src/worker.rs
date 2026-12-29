//! `Scenario::worker_loads`: a load that starts a real child process, as the router's model
//! worker is. A dead child stays a zombie until it is waited for here, as the real router
//! leaves it when it misses the exit.
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;

/// How long a `slow` load takes.
const SLOW_LOAD: Duration = Duration::from_millis(2500);

/// What the worker of a load does.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkerLoad {
    /// The worker exits with 1 and is not waited for; the model is listed `loading` until
    /// `POST /models/unload`, which reaps it and lists `unloaded`, `failed`.
    Dies,
    /// As `dies`, but the unload changes nothing.
    DiesStuck,
    /// A live worker beside a zombie that is not its own (the model before left it); the model
    /// is loaded after `SLOW_LOAD`.
    Slow,
}

#[derive(Default)]
pub(crate) struct Workers(Mutex<Vec<(String, Child)>>);

impl Workers {
    fn start(&self, id: &str, program: &str, args: &[&str]) {
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the worker");
        let mut w = self.0.lock().expect("workers lock");
        w.push((id.to_string(), child));
    }

    /// A worker that has already ended, or ends at once.
    pub(crate) fn dead(&self, id: &str) {
        self.start(id, "/bin/sh", &["-c", "exit 1"]);
    }

    pub(crate) fn live(&self, id: &str) {
        self.start(id, "/bin/sleep", &["60"]);
    }

    /// End and reap every worker of `id`.
    pub(crate) fn reap(&self, id: &str) {
        let mut w = self.0.lock().expect("workers lock");
        w.retain_mut(|(m, child)| {
            if m != id {
                return true;
            }
            // ignored: a worker that has exited cannot be killed
            let _ = child.kill();
            let _ = child.wait();
            false
        });
    }
}

/// The wait of a `slow` load.
pub(crate) async fn slow_load() {
    tokio::time::sleep(SLOW_LOAD).await;
}
