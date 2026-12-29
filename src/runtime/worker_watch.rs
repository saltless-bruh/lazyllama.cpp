//! A load whose worker process died (REQ-RT-022/AC2). Upstream `8cef8201a` can miss the exit of
//! a model worker: the worker stays a zombie child of the router, which lists the model as
//! `loading` until something wakes it. The kernel knows better, so `/proc` is asked. Nothing is
//! ever signalled from here.
use std::io;
use std::time::{Duration, Instant};

/// How long every poll must find the worker dead before it counts as dead.
const DEAD_FOR: Duration = Duration::from_secs(1);
/// How long the router may still list the load after it was told to unload.
const AFTER_UNLOAD: Duration = Duration::from_secs(5);

/// What the load does next.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Wait,
    /// Tell the router to unload the model: said once.
    Unload,
    /// The router was told and lists the load still.
    GiveUp,
}

/// The watch over one load.
#[derive(Default)]
pub(super) struct WorkerWatch {
    dead_since: Option<Instant>,
    unloaded_at: Option<Instant>,
}

impl WorkerWatch {
    /// One poll that found the model `loading`. `guard`: of the runtime that was asked.
    pub(super) async fn loading(&mut self, guard: Option<u32>) -> Verdict {
        if let Some(at) = self.unloaded_at {
            return if at.elapsed() < AFTER_UNLOAD {
                Verdict::Wait
            } else {
                Verdict::GiveUp
            };
        }
        let Some(guard) = guard else {
            return Verdict::Wait;
        };
        // a failed look is no evidence that the worker is dead
        let dead = tokio::task::spawn_blocking(move || worker_dead(guard))
            .await
            .unwrap_or(false);
        if !dead {
            self.dead_since = None;
            return Verdict::Wait;
        }
        if self.dead_since.get_or_insert_with(Instant::now).elapsed() < DEAD_FOR {
            return Verdict::Wait;
        }
        self.unloaded_at = Some(Instant::now());
        Verdict::Unload
    }

    /// A poll that did not find the model `loading`: the count starts again.
    pub(super) fn not_loading(&mut self) {
        self.dead_since = None;
    }

    pub(super) fn unload_was_sent(&self) -> bool {
        self.unloaded_at.is_some()
    }
}

/// The router (the guard's child that leads its own process group) has a zombie child and no
/// live one. A read of `/proc` that fails leaves that unknown, and unknown is not dead.
fn worker_dead(guard: u32) -> bool {
    let Some(of_guard) = children(guard) else {
        return false;
    };
    let stats = of_guard.into_iter().map(|p| stat(p).map(|s| (p, s)));
    known(stats).is_some_and(|of_guard| {
        of_guard
            .into_iter()
            .filter(|(p, s)| s.group == *p)
            .any(|(router, _)| children(router).is_some_and(|w| all_dead(w.into_iter().map(stat))))
    })
}

/// What a list of `/proc` reads found. A thing that is gone is simply not there; any other
/// failure leaves the whole list unknown (`None`).
fn known<T>(reads: impl IntoIterator<Item = io::Result<T>>) -> Option<Vec<T>> {
    reads
        .into_iter()
        .filter(|r| !r.as_ref().is_err_and(gone))
        .map(Result::ok)
        .collect()
}

/// A process or thread that ended: its files are missing, or a read of an open one says so.
fn gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
        || e.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
}

/// There is a worker, and every one that is there has ended and was not waited for.
fn all_dead(stats: impl IntoIterator<Item = io::Result<Stat>>) -> bool {
    known(stats).is_some_and(|w| !w.is_empty() && w.iter().all(|s| s.zombie))
}

/// The direct children of `pid`, from `/proc/<pid>/task/<tid>/children`; a kernel without that
/// file (`CONFIG_PROC_CHILDREN`) has every process asked for its parent. `None`: unknown.
fn children(pid: u32) -> Option<Vec<u32>> {
    if !std::path::Path::new(&format!("/proc/{pid}/task/{pid}/children")).exists() {
        return scan(pid);
    }
    let tasks = match std::fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(tasks) => tasks,
        Err(e) => return gone(&e).then(Vec::new),
    };
    // a thread that has just ended is gone: its children are with another thread
    let files = known(tasks.map(|t| std::fs::read_to_string(t?.path().join("children"))))?;
    Some(
        files
            .iter()
            .flat_map(|f| f.split_whitespace())
            .filter_map(|p| p.parse().ok())
            .collect(),
    )
}

fn scan(parent: u32) -> Option<Vec<u32>> {
    let processes = std::fs::read_dir("/proc").ok()?.filter_map(|e| match e {
        Ok(e) => {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            Some(stat(pid).map(|s| (pid, s)))
        }
        Err(e) => Some(Err(e)),
    });
    let children = known(processes)?
        .into_iter()
        .filter(|(_, s)| s.parent == parent)
        .map(|(pid, _)| pid);
    Some(children.collect())
}

struct Stat {
    zombie: bool,
    parent: u32,
    group: u32,
}

/// Fields 3 to 5 of `/proc/<pid>/stat`.
fn stat(pid: u32) -> io::Result<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let parsed = || {
        let mut fields = text.rsplit_once(')')?.1.split_whitespace();
        Some(Stat {
            zombie: matches!(fields.next()?, "Z" | "X"),
            parent: fields.next()?.parse().ok()?,
            group: fields.next()?.parse().ok()?,
        })
    };
    parsed().ok_or_else(|| io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::{Stat, all_dead, children, scan, stat as stat_of};
    use std::io::{Error, ErrorKind};
    use std::process::Command;

    /// Both ways of listing children agree, and tell a zombie from a live child.
    #[test]
    fn a_read_that_fails_leaves_the_workers_unknown_and_a_gone_one_is_not_there() {
        let stat = |zombie| {
            Ok(Stat {
                zombie,
                parent: 0,
                group: 0,
            })
        };
        let failed = |errno: rustix::io::Errno| Err(Error::from_raw_os_error(errno.raw_os_error()));
        // unknown, so not dead: the failed read may be the live worker
        assert!(!all_dead([stat(true), failed(rustix::io::Errno::MFILE)]));
        assert!(!all_dead([stat(true), failed(rustix::io::Errno::ACCESS)]));
        assert!(!all_dead([stat(true), Err(ErrorKind::InvalidData.into())]));
        // gone: a thread or child that ended between the listing and the read
        assert!(all_dead([stat(true), failed(rustix::io::Errno::NOENT)]));
        assert!(all_dead([failed(rustix::io::Errno::SRCH), stat(true)]));
        assert!(!all_dead([stat(false), failed(rustix::io::Errno::NOENT)]));
        assert!(!all_dead([failed(rustix::io::Errno::NOENT)]), "no worker");
        assert!(!all_dead([stat(true), stat(false)]), "a live one");
    }

    #[test]
    fn children_are_listed_and_a_zombie_is_told_from_a_live_one() {
        let mut live = Command::new("sleep").arg("30").spawn().unwrap();
        let mut dead = Command::new("true").spawn().unwrap();
        let zombie = |pid| stat_of(pid).ok().map(|s| s.zombie);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while zombie(dead.id()) != Some(true) {
            assert!(std::time::Instant::now() < end, "never a zombie");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let me = std::process::id();
        for listed in [children(me).unwrap(), scan(me).unwrap()] {
            assert!(listed.contains(&live.id()) && listed.contains(&dead.id()));
        }
        assert_eq!(zombie(live.id()), Some(false));
        live.kill().unwrap();
        live.wait().unwrap();
        dead.wait().unwrap();
        assert_eq!(zombie(dead.id()), None);
    }
}
