//! One daemon per user and runtime dir (REQ-DMN-008): an exclusive `flock` on `daemon.lock`,
//! which holds the PID. The kernel drops the lock when the process dies, so a crash never
//! leaves a stale lock behind.
use std::io::{Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Held for the daemon's lifetime; dropping it releases the lock.
pub struct LockGuard {
    _file: std::fs::File,
}

#[derive(Debug)]
pub enum LockError {
    /// Another daemon holds the lock; its PID when the file says.
    Held {
        pid: Option<u32>,
    },
    Io(std::io::Error),
}

pub fn acquire(path: &Path) -> Result<LockGuard, LockError> {
    use rustix::fs::{FlockOperation, flock};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(LockError::Io)?;
    if let Err(e) = flock(&file, FlockOperation::NonBlockingLockExclusive) {
        if e == rustix::io::Errno::WOULDBLOCK {
            let mut text = String::new();
            let _ = file.read_to_string(&mut text);
            return Err(LockError::Held {
                pid: text.trim().parse().ok(),
            });
        }
        return Err(LockError::Io(e.into()));
    }
    file.set_len(0).map_err(LockError::Io)?;
    file.rewind().map_err(LockError::Io)?;
    write!(file, "{}", std::process::id()).map_err(LockError::Io)?;
    file.flush().map_err(LockError::Io)?;
    Ok(LockGuard { _file: file })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    /// Verifies: REQ-DMN-008/AC1
    #[test]
    fn a_second_holder_is_refused_with_the_first_pid_and_freed_on_drop() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("daemon.lock");
        let first = acquire(&p).unwrap();
        match acquire(&p) {
            Err(LockError::Held { pid }) => assert_eq!(pid, Some(std::process::id())),
            other => panic!("expected Held, got {:?}", other.err()),
        }
        drop(first);
        assert!(acquire(&p).is_ok());
    }
}
