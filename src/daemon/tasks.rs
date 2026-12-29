//! Background-task supervision (REQ-ERR-004/AC2): a failed task is reported in log and status,
//! and restarted with back-off where restart is safe.
use crate::events::Event;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// First restart delay. Doubles per consecutive failure up to `BACKOFF_MAX_MS`: fast enough that
/// a one-off fault costs ~a second of telemetry, slow enough that a crash loop cannot spin.
pub const BACKOFF_START_MS: u64 = 500;
pub const BACKOFF_MAX_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRun {
    Running,
    Restarting,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskStatus {
    pub name: String,
    pub state: TaskRun,
    pub restarts: u32,
    pub last_error: Option<String>,
}

/// Status of every supervised task, for `/v1/status` (`tasks`).
#[derive(Clone, Default)]
pub struct TaskRegistry {
    inner: Arc<Mutex<BTreeMap<String, TaskStatus>>>,
}

impl TaskRegistry {
    pub fn snapshot(&self) -> Vec<TaskStatus> {
        match self.inner.lock() {
            Ok(m) => m.values().cloned().collect(),
            Err(p) => p.into_inner().values().cloned().collect(),
        }
    }

    fn update(&self, name: &str, f: impl FnOnce(&mut TaskStatus)) {
        let mut m = match self.inner.lock() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        let entry = m.entry(name.to_string()).or_insert_with(|| TaskStatus {
            name: name.to_string(),
            state: TaskRun::Running,
            restarts: 0,
            last_error: None,
        });
        f(entry);
    }
}

/// What a supervised task says when it ends.
pub trait TaskEnd: Send + 'static {
    fn why(self) -> String;
}

impl TaskEnd for () {
    fn why(self) -> String {
        "task ended unexpectedly".to_string()
    }
}

impl TaskEnd for String {
    fn why(self) -> String {
        self
    }
}

/// The delays between restarts: `initial`, doubling up to `max`. A task that sets `reset`
/// before it ends is started again after `initial`.
#[derive(Debug, Clone)]
pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
    pub reset: Arc<AtomicBool>,
}

impl Backoff {
    /// How long to wait now; `delay` moves on to the next one.
    fn take(&self, delay: &mut Duration) -> Duration {
        if self.reset.swap(false, Ordering::SeqCst) {
            *delay = self.initial;
        }
        let now = *delay;
        *delay = (now * 2).min(self.max);
        now
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff {
            initial: Duration::from_millis(BACKOFF_START_MS),
            max: Duration::from_millis(BACKOFF_MAX_MS),
            reset: Arc::default(),
        }
    }
}

/// Run `start()` and watch it. When the task ends (panic or return), record the failure, send
/// `Event::TaskFailed` to `notify`, and, if `restartable`, start it again after back-off.
pub fn supervise<F>(
    reg: TaskRegistry,
    name: &'static str,
    restartable: bool,
    notify: mpsc::Sender<Event>,
    start: F,
) -> JoinHandle<()>
where
    F: Fn() -> JoinHandle<()> + Send + 'static,
{
    let backoff = restartable.then(Backoff::default);
    supervise_with(reg, name.to_string(), backoff, notify, start)
}

/// As [`supervise`], for a task whose name is made at run time and whose delays are its own.
/// Without `backoff` the task is not started again.
pub fn supervise_with<F, T>(
    reg: TaskRegistry,
    name: String,
    backoff: Option<Backoff>,
    notify: mpsc::Sender<Event>,
    start: F,
) -> JoinHandle<()>
where
    F: Fn() -> JoinHandle<T> + Send + 'static,
    T: TaskEnd,
{
    reg.update(&name, |_| {});
    tokio::spawn(async move {
        let mut delay = backoff.as_ref().map_or(Duration::ZERO, |b| b.initial);
        loop {
            let error = match start().await {
                Ok(end) => end.why(),
                Err(e) if e.is_panic() => panic_text(e.into_panic()),
                Err(e) => e.to_string(),
            };
            let restartable = backoff.is_some();
            reg.update(&name, |t| {
                t.last_error = Some(error.clone());
                t.state = if restartable {
                    TaskRun::Restarting
                } else {
                    TaskRun::Failed
                };
            });
            // ignored: the hub owns the receiver for the daemon's lifetime; if it is gone the daemon is shutting down
            let _ = notify
                .send(Event::TaskFailed {
                    name: name.clone(),
                    error,
                    restartable,
                })
                .await;
            let Some(b) = &backoff else {
                return;
            };
            tokio::time::sleep(b.take(&mut delay)).await;
            reg.update(&name, |t| {
                t.restarts += 1;
                t.state = TaskRun::Running;
            });
        }
    })
}

/// Watch a task that must not be restarted (the proxy listener: restarting it would need a
/// re-bind the daemon cannot promise). Its end is reported like any supervised failure.
pub fn watch_once(
    reg: TaskRegistry,
    name: &'static str,
    notify: mpsc::Sender<Event>,
    handle: JoinHandle<()>,
) {
    let once = std::sync::Mutex::new(Some(handle));
    supervise(reg, name, false, notify, move || {
        once.lock()
            .ok()
            .and_then(|mut h| h.take())
            .unwrap_or_else(|| tokio::spawn(async {}))
    });
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        format!("panicked: {s}")
    } else if let Some(s) = p.downcast_ref::<String>() {
        format!("panicked: {s}")
    } else {
        "panicked".to_string()
    }
}

/// What the port audit takes for the runtime, from the config and the process of this moment.
pub(super) async fn expected_listener(
    rt: Arc<crate::runtime::Runtime>,
    reload: Arc<super::reload::ReloadCtx>,
) -> crate::telemetry::port_audit::Expected {
    let supervised = match rt.instances() {
        Some(i) => i.main_pid().await,
        None => None,
    };
    let cfg = reload.config().await;
    let servers = cfg.runtimes.values().map(|r| r.server.clone()).collect();
    expected_of(servers, supervised).await
}

/// The tree of the runtime comes from `/proc`, so it is read off the worker (REQ-ARCH-006/AC1).
async fn expected_of(
    servers: Vec<PathBuf>,
    supervised: Option<u32>,
) -> crate::telemetry::port_audit::Expected {
    use crate::telemetry::port_audit::Expected;
    let read = move || Expected::new(servers.iter().map(PathBuf::as_path), supervised);
    // the task fails only if it panics or the daemon ends; the plain answer is then right for an
    // unrenamed server, and the next audit asks again
    tokio::task::spawn_blocking(read)
        .await
        .unwrap_or_else(|_| Expected::new([], None))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn flaky(calls: Arc<AtomicUsize>) -> impl Fn() -> JoinHandle<()> + Send + 'static {
        move || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                if n == 0 {
                    panic!("boom");
                }
                std::future::pending::<()>().await;
            })
        }
    }

    /// Verifies: REQ-ERR-004/AC2
    #[tokio::test]
    async fn failed_restartable_task_is_reported_and_restarted() {
        let reg = TaskRegistry::default();
        let (tx, mut rx) = mpsc::channel(8);
        let calls = Arc::new(AtomicUsize::new(0));
        let _h = supervise(reg.clone(), "hw_poller", true, tx, flaky(calls.clone()));
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("failure reported within 2 s")
            .expect("event");
        match ev {
            Event::TaskFailed {
                name,
                error,
                restartable,
            } => {
                assert_eq!(name, "hw_poller");
                assert!(error.contains("boom"), "{error}");
                assert!(restartable);
            }
            other => panic!("unexpected {other:?}"),
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let s = reg.snapshot();
            if s[0].restarts == 1 && s[0].state == TaskRun::Running {
                assert!(s[0].last_error.as_deref().unwrap_or("").contains("boom"));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "not restarted: {s:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    /// Verifies: REQ-ERR-004/AC2
    #[tokio::test]
    async fn non_restartable_failure_is_reported_and_not_restarted() {
        let reg = TaskRegistry::default();
        let (tx, mut rx) = mpsc::channel(8);
        let calls = Arc::new(AtomicUsize::new(0));
        let h = supervise(reg.clone(), "proxy", false, tx, flaky(calls.clone()));
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap();
        assert!(matches!(
            ev,
            Some(Event::TaskFailed {
                restartable: false,
                ..
            })
        ));
        h.await.unwrap();
        assert_eq!(reg.snapshot()[0].state, TaskRun::Failed);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Verifies: REQ-RT-023/AC4
    #[test]
    fn a_delay_doubles_to_the_maximum_and_a_reset_starts_it_again() {
        let b = Backoff {
            initial: Duration::from_secs(2),
            max: Duration::from_secs(5),
            reset: Arc::default(),
        };
        let mut delay = b.initial;
        let mut next = || b.take(&mut delay).as_secs();
        assert_eq!([next(), next(), next(), next()], [2, 4, 5, 5]);
        b.reset.store(true, Ordering::SeqCst);
        assert_eq!([next(), next()], [2, 4]);
    }

    /// Verifies: REQ-RT-023/AC4, REQ-ERR-004/AC2
    ///
    /// A task with its own name and delays: each delay doubles up to the maximum, and a task
    /// that asks for it starts from the initial one again.
    #[tokio::test]
    async fn own_delays_double_to_the_maximum_and_reset() {
        let reg = TaskRegistry::default();
        let (tx, mut rx) = mpsc::channel(32);
        let backoff = Backoff {
            initial: Duration::from_millis(200),
            max: Duration::from_millis(500),
            reset: Arc::default(),
        };
        let reset = backoff.reset.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let starts = Arc::new(Mutex::new(Vec::new()));
        let seen = starts.clone();
        let id = String::from("embed");
        let task = supervise_with(reg.clone(), format!("helper:{id}"), Some(backoff), tx, {
            move || {
                seen.lock().unwrap().push(tokio::time::Instant::now());
                let n = calls.fetch_add(1, Ordering::SeqCst);
                if n == 4 {
                    reset.store(true, Ordering::SeqCst);
                }
                tokio::spawn(async move { format!("run {n} ended") })
            }
        });
        for _ in 0..6 {
            rx.recv().await.unwrap();
        }
        task.abort();
        let at = starts.lock().unwrap().clone();
        let gaps: Vec<u128> = at.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
        for (gap, delay) in gaps.iter().zip([200, 400, 500, 500, 200]) {
            assert!(*gap >= delay, "{gaps:?}");
        }
        let status = &reg.snapshot()[0];
        assert_eq!(status.name, "helper:embed");
        assert_eq!(status.last_error.as_deref(), Some("run 5 ended"));
    }

    /// Verifies: REQ-ARCH-006/AC1
    ///
    /// The read of `/proc` waits for a blocking thread. The only one is taken, so a read on the
    /// worker thread itself would end at the first poll.
    #[test]
    fn the_expected_processes_are_read_off_the_worker_threads() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let busy = tokio::task::spawn_blocking(move || held.recv());
            let mut reading = std::pin::pin!(expected_of(Vec::new(), Some(std::process::id())));
            tokio::select! {
                biased;
                _ = &mut reading => panic!("read on the worker thread"),
                () = std::future::ready(()) => {}
            }
            drop(release);
            reading.await;
            assert!(busy.await.is_ok());
        });
    }
}
