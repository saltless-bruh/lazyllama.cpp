//! A load whose worker process died (REQ-RT-022/AC2). Upstream `8cef8201a` can miss the exit of
//! a model worker: the worker stays a zombie child of the router, which lists the model as
//! `loading` until something wakes it. The kernel knows better, so `/proc` is asked. Nothing is
//! ever signalled from here.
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
/// live one.
fn worker_dead(guard: u32) -> bool {
    children(guard)
        .into_iter()
        .filter(|&p| stat(p).is_some_and(|s| s.group == p))
        .any(|router| {
            let workers: Vec<bool> = children(router).into_iter().filter_map(zombie).collect();
            !workers.is_empty() && workers.iter().all(|&z| z)
        })
}

/// The direct children of `pid`, from `/proc/<pid>/task/<tid>/children`; a kernel without that
/// file (`CONFIG_PROC_CHILDREN`) has every process asked for its parent.
fn children(pid: u32) -> Vec<u32> {
    if !std::path::Path::new(&format!("/proc/{pid}/task/{pid}/children")).exists() {
        return scan(pid);
    }
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        // a thread that has just ended has no file: its children are with another thread
        .filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|f| {
            f.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}

fn scan(parent: u32) -> Vec<u32> {
    let Ok(all) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    all.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&p| stat(p).is_some_and(|s| s.parent == parent))
        .collect()
}

struct Stat {
    zombie: bool,
    parent: u32,
    group: u32,
}

/// Fields 3 to 5 of `/proc/<pid>/stat`; `None` when the process is gone.
fn stat(pid: u32) -> Option<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = text.rsplit_once(')')?.1.split_whitespace();
    Some(Stat {
        zombie: matches!(fields.next()?, "Z" | "X"),
        parent: fields.next()?.parse().ok()?,
        group: fields.next()?.parse().ok()?,
    })
}

/// Whether `pid` has ended and was not waited for; `None` when it is gone.
fn zombie(pid: u32) -> Option<bool> {
    stat(pid).map(|s| s.zombie)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::{children, scan, zombie};
    use std::process::Command;

    /// Both ways of listing children agree, and tell a zombie from a live child.
    #[test]
    fn children_are_listed_and_a_zombie_is_told_from_a_live_one() {
        let mut live = Command::new("sleep").arg("30").spawn().unwrap();
        let mut dead = Command::new("true").spawn().unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while zombie(dead.id()) != Some(true) {
            assert!(std::time::Instant::now() < end, "never a zombie");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let me = std::process::id();
        for listed in [children(me), scan(me)] {
            assert!(listed.contains(&live.id()) && listed.contains(&dead.id()));
        }
        assert_eq!(zombie(live.id()), Some(false));
        live.kill().unwrap();
        live.wait().unwrap();
        dead.wait().unwrap();
        assert_eq!(zombie(dead.id()), None);
    }
}
