//! Probes that need a process or a server (REQ-RT-003/AC1): run the runtime's `--help` and
//! `--version` with the hermetic env, look for the trace executable, scan the runtime's own
//! files for env names, and ask a running server. Each answer keeps its provenance and its
//! evidence. A value that could not be measured is left out, never guessed (INV-18).
use super::capability::{Capability, CapabilitySet, Provenance, from_help};
use super::env::EffectiveEnv;
use crate::config::STARTUP_MS;
use crate::model::params::{FlagSpec, PARAMS};
use rustix::process::{Pid, Signal, kill_process_group};
use std::collections::BTreeMap;
use std::io::{BufRead, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Read size of the env-name scan.
const SCAN_CHUNK: usize = 1 << 20;
/// Files next to the server that hold the runtime's code: the scan reads these too.
const LIB_PREFIXES: &[&str] = &["libggml", "libllama", "libmtmd"];

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("cannot run {path} {arg}: {source}")]
    Spawn {
        path: PathBuf,
        arg: &'static str,
        source: std::io::Error,
    },
    #[error("cannot scan the files of {path} for env names: {reason}")]
    Scan { path: PathBuf, reason: String },
    #[error("{path} {arg} did not answer within {after_ms} ms; the probe ended the process")]
    Timeout {
        path: PathBuf,
        arg: &'static str,
        after_ms: u64,
    },
    #[error("{path} {arg} exited with {}: {stderr}", code.map_or_else(|| "a signal".to_string(), |c| c.to_string()))]
    Exit {
        path: PathBuf,
        arg: &'static str,
        code: Option<i32>,
        stderr: String,
    },
}

/// The process group of a probe, killed when the probe is dropped before its end was seen: by the
/// time limit, or by a caller that gives up (a daemon that stops). `kill_on_drop` alone would end
/// the started process and leave what it started. Held after the `Child`, so it drops before it,
/// while the group id is still that of the unreaped child.
struct ProbeGroup(Option<Pid>);

impl Drop for ProbeGroup {
    fn drop(&mut self) {
        // by the exact group id that this probe created: never a kill by name (INV-09)
        if let Some(pgid) = self.0 {
            // ignored: the group has ended already
            let _ = kill_process_group(pgid, Signal::KILL);
        }
    }
}

/// Run `<server> <arg>` with exactly the env given. The process gets `STARTUP_MS`; at the end
/// of that time the exact process that was started is killed and reaped (INV-09). The text is
/// stdout then stderr: some builds print their help or version on one stream, some on the other.
async fn run(server: &Path, env: &EffectiveEnv, arg: &'static str) -> Result<String, ProbeError> {
    let fail = |source| ProbeError::Spawn {
        path: server.to_path_buf(),
        arg,
        source,
    };
    let mut child = tokio::process::Command::new(server)
        .arg(arg)
        .env_clear()
        .envs(env.vars())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Its own group, so that a timeout ends everything the probe started, by exact group id.
        .process_group(0)
        .spawn()
        .map_err(fail)?;
    let mut group = ProbeGroup(child.id().and_then(|p| Pid::from_raw(p as i32)));
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let answer = async {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let read_out = async {
            if let Some(s) = out.as_mut() {
                s.read_to_end(&mut o).await?;
            }
            Ok::<(), std::io::Error>(())
        };
        let read_err = async {
            if let Some(s) = err.as_mut() {
                s.read_to_end(&mut e).await?;
            }
            Ok::<(), std::io::Error>(())
        };
        let (a, b) = tokio::join!(read_out, read_err);
        a?;
        b?;
        let status = child.wait().await?;
        // reaped: the id is free to be used again
        group.0 = None;
        Ok::<_, std::io::Error>((status, o, e))
    };
    match tokio::time::timeout(Duration::from_millis(STARTUP_MS), answer).await {
        Ok(Ok((status, o, e))) if status.success() => Ok(format!(
            "{}\n{}",
            String::from_utf8_lossy(&o),
            String::from_utf8_lossy(&e)
        )),
        Ok(Ok((status, _, e))) => Err(ProbeError::Exit {
            path: server.to_path_buf(),
            arg,
            code: status.code(),
            stderr: String::from_utf8_lossy(&e).trim().to_string(),
        }),
        Ok(Err(source)) => Err(fail(source)),
        Err(_) => {
            // the group first, then the child itself by its handle, which reaps it
            drop(group);
            let _ = child.kill().await;
            Err(ProbeError::Timeout {
                path: server.to_path_buf(),
                arg,
                after_ms: STARTUP_MS,
            })
        }
    }
}

fn is_executable_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn trace_capability(trace: Option<&Path>) -> Capability {
    let (present, evidence) = match trace {
        Some(t) if is_executable_file(t) => {
            (true, format!("{} is an executable file", t.display()))
        }
        Some(t) => (false, format!("{} is not an executable file", t.display())),
        None => (
            false,
            "the runtime has no moe_trace executable configured".to_string(),
        ),
    };
    Capability {
        present,
        variant: None,
        provenance: Provenance::ProbeBinary,
        evidence: Some(evidence),
    }
}

/// The llama.cpp libraries in the directory of `server`, sorted by name. This is the one
/// definition of "the libraries of a build": the env scan and the fingerprint both use it.
/// An entry of that name that cannot be read is an error, not a library less.
pub(super) fn build_libs(server: &Path) -> std::io::Result<Vec<PathBuf>> {
    let Some(dir) = server.parent() else {
        return Ok(Vec::new());
    };
    let mut libs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !LIB_PREFIXES.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::metadata(&path)
            .map_err(|e| std::io::Error::other(format!("cannot read {}: {e}", path.display())))?;
        if meta.is_file() {
            libs.push(path);
        }
    }
    libs.sort();
    Ok(libs)
}

/// The server and its libraries. A directory that cannot be read gives the server alone.
fn runtime_files(server: &Path) -> Vec<PathBuf> {
    let mut files = vec![server.to_path_buf()];
    files.extend(build_libs(server).unwrap_or_default());
    files
}

/// Does the file hold `needle`? `skip_until` jumps to the next byte that could start a match
/// with the optimized search of the standard library, so a library of hundreds of MiB is read
/// at disk speed. After a miss the reader steps back over the bytes it checked.
fn file_has(path: &Path, needle: &[u8]) -> std::io::Result<bool> {
    let Some((&first, rest)) = needle.split_first() else {
        return Ok(true);
    };
    let mut r = std::io::BufReader::with_capacity(SCAN_CHUNK, std::fs::File::open(path)?);
    let mut tail = vec![0u8; rest.len()];
    loop {
        let skipped = r.skip_until(first)?;
        if skipped == 0 {
            return Ok(false);
        }
        // `skip_until` stops at the end of the file without the byte.
        let mut seen = 0;
        while seen < tail.len() {
            let n = r.read(&mut tail[seen..])?;
            if n == 0 {
                return Ok(false);
            }
            seen += n;
        }
        if tail == rest {
            return Ok(true);
        }
        r.seek_relative(-i64::try_from(rest.len()).unwrap_or(i64::MAX))?;
    }
}

/// Env capabilities: the registry names the variable of each, the runtime's own files say
/// whether they know it. Left out when the server file cannot be read.
fn env_capabilities(server: &Path) -> std::io::Result<Vec<(String, Capability)>> {
    let files = runtime_files(server);
    if std::fs::File::open(server).is_err() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for spec in PARAMS {
        let (FlagSpec::Env(var), Some(cap)) = (spec.flag, spec.capability) else {
            continue;
        };
        let mut found = None;
        for f in &files {
            if file_has(f, var.as_bytes())? {
                found = Some(f);
                break;
            }
        }
        let evidence = match found {
            Some(f) => format!("{var} is in {}", f.display()),
            None => format!("{var} is in none of {} file(s) of the runtime", files.len()),
        };
        out.push((
            cap.to_string(),
            Capability {
                present: found.is_some(),
                variant: None,
                provenance: Provenance::ProbeBinary,
                evidence: Some(evidence),
            },
        ));
    }
    Ok(out)
}

/// The result of the scan task. A scan that panicked or could not read a file is an error
/// with its reason, never an empty set that reads as "no capability" (INV-18).
fn scan_outcome(
    server: &Path,
    joined: Result<std::io::Result<Vec<(String, Capability)>>, tokio::task::JoinError>,
) -> Result<Vec<(String, Capability)>, ProbeError> {
    let scan_err = |reason: String| ProbeError::Scan {
        path: server.to_path_buf(),
        reason,
    };
    joined
        .map_err(|e| scan_err(e.to_string()))?
        .map_err(|e| scan_err(e.to_string()))
}

/// Probe a build: `--help` and `--version` with the hermetic env, the trace executable, and the
/// env names in the runtime's files. `_bench` is accepted for the runtime definition's sake:
/// no Appendix C capability depends on it, the benchmark lab reads the path itself.
pub async fn probe(
    server: &Path,
    env: &EffectiveEnv,
    _bench: Option<&Path>,
    trace: Option<&Path>,
) -> Result<CapabilitySet, ProbeError> {
    let help = run(server, env, "--help").await?;
    let version = run(server, env, "--version").await?;
    let mut set = from_help(&help, &version);
    set.insert("moe_trace", trace_capability(trace));
    let path = server.to_path_buf();
    let scanned = scan_outcome(
        server,
        tokio::task::spawn_blocking(move || env_capabilities(&path)).await,
    )?;
    for (name, c) in scanned {
        set.insert(&name, c);
    }
    Ok(set)
}

/// What a running server's API showed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApiCaps {
    found: BTreeMap<String, Capability>,
    unknown: BTreeMap<String, String>,
}

impl ApiCaps {
    pub fn get(&self, name: &str) -> Option<&Capability> {
        self.found.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Capability)> {
        self.found.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The capabilities that the API did not tell, each with why.
    pub fn unknown(&self) -> impl Iterator<Item = (&str, &str)> {
        self.unknown.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

fn api_cap(present: bool, evidence: String) -> Capability {
    Capability {
        present,
        variant: None,
        provenance: Provenance::ProbeApi,
        evidence: Some(evidence),
    }
}

/// Ask a running server: `GET /models` shows the router's explicit load API (entries with a
/// `status`), `GET /metrics` shows the metrics endpoint. Read only: nothing is loaded. `key`
/// is the runtime's own, so the caller gives it only for a port shown to be that runtime's.
pub async fn probe_api(base: &reqwest::Url, key: Option<&str>) -> ApiCaps {
    let mut out = BTreeMap::new();
    let mut unknown = BTreeMap::new();
    // no proxy from the environment: the probe is of a loopback runtime
    let Ok(http) = super::health::loopback_client() else {
        return ApiCaps::default();
    };
    let get = |path: &str| {
        let url = base.join(path.trim_start_matches('/'));
        let http = http.clone();
        async move {
            let url = url.map_err(|e| e.to_string())?;
            let mut request = http.get(url).timeout(Duration::from_millis(STARTUP_MS));
            if let Some(key) = key {
                request = request.bearer_auth(key);
            }
            request.send().await.map_err(|e| e.to_string())
        }
    };
    match get("/models").await {
        Err(e) => {
            out.insert(
                "model_load_api".to_string(),
                api_cap(false, format!("GET /models failed: {e}")),
            );
        }
        Ok(r) if !r.status().is_success() => {
            let msg = format!("GET /models answered {}", r.status());
            out.insert("model_load_api".to_string(), api_cap(false, msg));
        }
        Ok(r) => {
            let body: serde_json::Value = r.json().await.unwrap_or_default();
            let list = body.get("data").and_then(|d| d.as_array());
            match list {
                Some(l) if !l.is_empty() => {
                    let router = l.iter().all(|m| m.get("status").is_some());
                    let msg = if router {
                        "GET /models lists models with a status".to_string()
                    } else {
                        "GET /models lists models without a status".to_string()
                    };
                    out.insert("model_load_api".to_string(), api_cap(router, msg));
                }
                // An empty list cannot tell a router from a single-model server: not measured.
                _ => {}
            }
        }
    }
    match get("/metrics").await {
        Err(e) => {
            unknown.insert("metrics".to_string(), format!("GET /metrics failed: {e}"));
        }
        // a router asks for a model name, whether metrics are on or not
        Ok(r) if r.status() == reqwest::StatusCode::BAD_REQUEST => {
            let why = format!("GET /metrics without a model answered {}", r.status());
            unknown.insert("metrics".to_string(), why);
        }
        Ok(r) => {
            let ok = r.status().is_success();
            out.insert(
                "metrics".to_string(),
                api_cap(ok, format!("GET /metrics answered {}", r.status())),
            );
        }
    }
    ApiCaps {
        found: out,
        unknown,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may unwrap: a panic is the failure signal
mod tests {
    use super::file_has;

    fn has(content: &[u8], needle: &[u8]) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        std::fs::write(&p, content).unwrap();
        file_has(&p, needle).unwrap()
    }

    #[tokio::test]
    #[allow(clippy::panic)]
    async fn a_failed_scan_is_an_error_not_an_empty_set() {
        let server = std::path::Path::new("/opt/rt/llama-server");
        let panicked = tokio::task::spawn_blocking(|| -> std::io::Result<Vec<_>> {
            panic!("scan task panicked")
        })
        .await;
        let err = super::scan_outcome(server, panicked).unwrap_err();
        assert!(err.to_string().contains("scan task panicked"), "{err}");
        let unreadable = tokio::task::spawn_blocking(|| -> std::io::Result<Vec<_>> {
            Err(std::io::Error::other("libggml-cuda.so: permission denied"))
        })
        .await;
        let err = super::scan_outcome(server, unreadable).unwrap_err();
        assert!(err.to_string().contains("permission denied"), "{err}");
        assert!(
            super::scan_outcome(server, tokio::task::spawn_blocking(|| Ok(Vec::new())).await)
                .is_ok()
        );
    }

    #[test]
    fn finds_a_name_after_a_false_start_and_at_the_edges() {
        assert!(has(b"GGML_GGML_CUDA", b"GGML_CUDA"));
        assert!(has(b"GGGGML_CUDA", b"GGML_CUDA"));
        assert!(has(b"GGML_CUDA", b"GGML_CUDA"));
        assert!(!has(b"GGML_CUD", b"GGML_CUDA"));
        assert!(!has(b"", b"GGML_CUDA"));
    }
}
