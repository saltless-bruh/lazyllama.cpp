//! The runtime fingerprint (REQ-RT-006): which build of the runtime a record is about. Every
//! field says where it came from, and a field that cannot be determined is `null` with the
//! reason in its source (INV-18). Git facts are read from files, never from a `git` process,
//! and nothing is written into the runtime's directory (INV-12).
use super::capability::CapabilitySet;
use super::capability_probe::build_libs;
use super::fingerprint_git::{Declared, GitFacts, cross_check, read_facts};
use crate::config::RuntimeDef;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// Read size of the hash: a CUDA library of hundreds of MiB is never held in memory whole.
const HASH_CHUNK: usize = 1 << 20;

/// A value and where it came from. When `value` is `None`, `source` says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sourced<T> {
    pub value: Option<T>,
    pub source: String,
}

impl<T> Sourced<T> {
    pub fn found(value: T, source: impl Into<String>) -> Self {
        Self {
            value: Some(value),
            source: source.into(),
        }
    }

    pub fn unknown(reason: impl Into<String>) -> Self {
        Self {
            value: None,
            source: reason.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fingerprint {
    pub runtime_id: Sourced<String>,
    pub repository: Sourced<String>,
    pub branch: Sourced<String>,
    pub commit: Sourced<String>,
    pub server_sha256: Sourced<String>,
    /// `(file name, SHA-256)` of the llama/ggml libraries in the server's directory.
    pub libs: Sourced<Vec<(String, String)>>,
    pub build_date: Sourced<String>,
    pub compiler: Sourced<String>,
    pub cuda_version: Sourced<String>,
    pub capabilities: Sourced<CapabilitySet>,
}

/// The SHA-256 of a file, read in chunks.
fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn hash_server(server: &Path) -> Sourced<String> {
    match sha256_file(server) {
        Ok(h) => Sourced::found(h, format!("sha256 of {}", server.display())),
        Err(e) => Sourced::unknown(format!("cannot hash {}: {e}", server.display())),
    }
}

/// What the library hashes cover, said wherever they are reported.
pub(super) const LIB_SOURCE: &str = "sha256 of the libllama*, libggml* and libmtmd* files";

fn hash_libs(server: &Path) -> Sourced<Vec<(String, String)>> {
    let dir = server.parent().unwrap_or_else(|| Path::new("."));
    let files = match build_libs(server) {
        Ok(f) => f,
        Err(e) => return Sourced::unknown(format!("cannot list {}: {e}", dir.display())),
    };
    let mut libs = Vec::with_capacity(files.len());
    for f in &files {
        let name = f
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match sha256_file(f) {
            Ok(h) => libs.push((name, h)),
            Err(e) => return Sourced::unknown(format!("cannot hash {}: {e}", f.display())),
        }
    }
    let src = if libs.is_empty() {
        format!("no llama.cpp library in {}", dir.display())
    } else {
        format!("{LIB_SOURCE} in {}", dir.display())
    };
    Sourced::found(libs, src)
}

/// Whether the server and its libraries at `server` still hash to what `f` says, measured the
/// way `f` was.
pub(super) async fn unchanged(f: &Fingerprint, server: &Path) -> bool {
    let (exe, libs) = (f.server_sha256.value.clone(), f.libs.value.clone());
    let server = server.to_path_buf();
    let same = tokio::task::spawn_blocking(move || {
        exe.is_some() && hash_server(&server).value == exe && hash_libs(&server).value == libs
    });
    same.await.unwrap_or(false)
}

/// What makes two builds the same build for validation and promotion: the executable and the
/// llama/ggml libraries beside it (a rebuild can leave the executable unchanged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub server_sha256: String,
    /// `(file name, SHA-256)`, sorted by name.
    pub libs: Vec<(String, String)>,
}

/// The build at `server`, hashed now and never from a cache. A link is followed, so the
/// libraries are those beside the real file. `Err` says what cannot be measured (INV-18).
pub async fn build_identity(server: &Path) -> Result<Build, String> {
    let server = server.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let real = std::fs::canonicalize(&server)
            .map_err(|e| format!("cannot read {}: {e}", server.display()))?;
        let exe = hash_server(&real);
        let libs = hash_libs(&real);
        Ok(Build {
            server_sha256: exe.value.ok_or(exe.source)?,
            libs: libs.value.ok_or(libs.source)?,
        })
    })
    .await
    .map_err(|e| format!("the hash task failed: {e}"))?
}

/// The SHA-256 of a large file, read in chunks on the blocking pool.
pub async fn hash_file(path: &Path) -> Result<String, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        sha256_file(&path).map_err(|e| format!("cannot hash {}: {e}", path.display()))
    })
    .await
    .map_err(|e| format!("the hash task failed: {e}"))?
}

/// One field of the `--version` text: the first line that `pick` reads a value from.
fn version_line(
    caps: &CapabilitySet,
    what: &str,
    pick: impl Fn(&str) -> Option<String>,
) -> Sourced<String> {
    let Some(text) = caps.version_text() else {
        return Sourced::unknown(format!("{what}: --version was not read for this runtime"));
    };
    match text
        .lines()
        .map(str::trim)
        .find_map(|l| pick(l).map(|v| (l, v)))
    {
        Some((line, v)) => Sourced::found(v, format!("--version line {line:?}")),
        None => Sourced::unknown(format!("{what}: the --version text has no such line")),
    }
}

/// No captured binary prints a build date or a CUDA version: null until a fixture shows the line.
fn not_reported() -> Sourced<String> {
    Sourced::unknown("not reported by `--version` (no fixture-verified line; T4.13)")
}

/// `built with GNU 13.3.0 for Linux x86_64` gives `GNU 13.3.0`.
fn compiler_of(line: &str) -> Option<String> {
    let rest = line.strip_prefix("built with ")?;
    let c = rest.rsplit_once(" for ").map_or(rest, |(c, _)| c).trim();
    (!c.is_empty()).then(|| c.to_string())
}

/// The fingerprint of runtime `id` as defined by `def`, with the capabilities probed for it.
/// The files are read on the blocking pool; nothing is written.
pub async fn compute(id: &str, def: &RuntimeDef, caps: CapabilitySet) -> Fingerprint {
    let server = def.server.clone();
    let (root, repository, branch) = (def.root.clone(), def.repository.clone(), def.branch.clone());
    let owned_id = id.to_string();
    let version = caps.version_text().map(str::to_string);
    let files = tokio::task::spawn_blocking(move || {
        let declared = Declared {
            id: &owned_id,
            repository: repository.as_deref(),
            branch: branch.as_deref(),
        };
        let git = read_facts(root.as_deref(), &declared);
        let git = cross_check(git, version.as_deref(), &declared);
        (git, hash_server(&server), hash_libs(&server))
    })
    .await;
    let (git, server_sha256, libs) = files.unwrap_or_else(|e| {
        let why = format!("the fingerprint task failed: {e}");
        let git = GitFacts {
            repository: Sourced::unknown(why.clone()),
            branch: Sourced::unknown(why.clone()),
            commit: Sourced::unknown(why.clone()),
        };
        (git, Sourced::unknown(why.clone()), Sourced::unknown(why))
    });
    Fingerprint {
        runtime_id: Sourced::found(id.to_string(), "config: the runtime id".to_string()),
        repository: git.repository,
        branch: git.branch,
        commit: git.commit,
        server_sha256,
        libs,
        build_date: not_reported(),
        compiler: version_line(&caps, "compiler", compiler_of),
        cuda_version: not_reported(),
        capabilities: Sourced::found(
            caps,
            "probe of the runtime: --help, --version, binary scan, overrides",
        ),
    }
}
