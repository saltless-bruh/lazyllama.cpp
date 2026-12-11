//! Where the daemon keeps its runtime files: `$XDG_RUNTIME_DIR/saltnitor/` (REQ-SEC-008/AC1).
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// `sun_path` holds 108 bytes including the trailing NUL.
pub const SOCKET_PATH_MAX: usize = 107;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub dir: PathBuf,
    pub socket: PathBuf,
    pub token: PathBuf,
    pub lock: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathsError {
    Unset,
    TooLong { path: PathBuf, max: usize },
}

impl std::fmt::Display for PathsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathsError::Unset => write!(
                f,
                "XDG_RUNTIME_DIR is not set; the daemon keeps its socket, lock and admin token \
                 there (a systemd user unit sets it; a system unit needs RuntimeDirectory= and \
                 Environment=XDG_RUNTIME_DIR=/run)"
            ),
            PathsError::TooLong { path, max } => write!(
                f,
                "socket path {} is longer than {max} bytes; use a shorter XDG_RUNTIME_DIR",
                path.display()
            ),
        }
    }
}

impl RuntimePaths {
    /// Resolve from the environment. Empty counts as unset.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Result<RuntimePaths, PathsError> {
        let base = get("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .ok_or(PathsError::Unset)?;
        let dir = PathBuf::from(base).join("saltnitor");
        let socket = dir.join("saltnitor.sock");
        if socket.as_os_str().len() > SOCKET_PATH_MAX {
            return Err(PathsError::TooLong {
                path: socket,
                max: SOCKET_PATH_MAX,
            });
        }
        Ok(RuntimePaths {
            token: dir.join("admin.token"),
            lock: dir.join("daemon.lock"),
            socket,
            dir,
        })
    }

    /// Create the directory with mode 0700, or tighten an existing one to 0700.
    pub fn ensure_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
    use super::*;

    fn env(v: &str) -> impl Fn(&str) -> Option<String> + '_ {
        move |k| (k == "XDG_RUNTIME_DIR").then(|| v.to_string())
    }

    /// Verifies: REQ-SEC-008/AC1
    #[test]
    fn paths_live_under_xdg_runtime_dir() {
        let p = RuntimePaths::from_env(&env("/run/user/1000")).unwrap();
        assert_eq!(
            p.socket,
            PathBuf::from("/run/user/1000/saltnitor/saltnitor.sock")
        );
        assert_eq!(
            p.token,
            PathBuf::from("/run/user/1000/saltnitor/admin.token")
        );
        assert_eq!(
            p.lock,
            PathBuf::from("/run/user/1000/saltnitor/daemon.lock")
        );
    }

    #[test]
    fn unset_or_empty_is_refused() {
        assert_eq!(RuntimePaths::from_env(&|_| None), Err(PathsError::Unset));
        assert_eq!(RuntimePaths::from_env(&env("")), Err(PathsError::Unset));
    }

    #[test]
    fn long_runtime_dir_is_refused_with_a_clear_error() {
        let long = format!("/tmp/{}", "x".repeat(100));
        let e = RuntimePaths::from_env(&env(&long)).unwrap_err();
        assert!(matches!(e, PathsError::TooLong { max: 107, .. }));
        assert!(e.to_string().contains("107 bytes"), "{e}");
    }
}
