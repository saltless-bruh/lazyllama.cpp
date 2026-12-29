//! Validation records on disk (REQ-RT-012/AC2, REQ-RT-013/AC1): one JSON file per validation
//! under `<data dir>/validation/`, mode 0600, written whole and never overwritten. The file
//! name holds the order of the records and the start of the build's hash, so a damaged file
//! can still be placed: it is reported and never counts as a pass.
use crate::config::ConfigV2;
use crate::runtime::fingerprint::Build;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The layout of a record. A file of another one, or with a field missing, is not a pass.
pub const RECORD_SCHEMA: u32 = 1;
/// What a pass must show: every step of the smoke test and the check of the build.
const REQUIRED_EVIDENCE: [&str; 5] = [
    "smoke:health",
    "smoke:identity",
    "smoke:model_ready",
    "smoke:chat_stream",
    "build_unchanged",
];
/// Characters of the binary hash in a file name.
const NAME_HASH: usize = 16;
/// Width of the order number in a file name, so names sort as numbers.
const NAME_ORDER: usize = 32;

/// `storage.data_dir`/validation, else the state dir's (requirements §6 names no default data
/// dir; REQ-CFG-009 allows the state dir).
pub fn dir(cfg: &ConfigV2, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    cfg.storage
        .data_dir
        .clone()
        .unwrap_or_else(|| super::presets::state_dir(env))
        .join("validation")
}

/// What a stored record says about its build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub path: PathBuf,
    pub order: u128,
    pub runtime: String,
    pub pass: bool,
    pub build: Option<Build>,
    /// What a record that says it passed does not show; `None` for a complete one.
    pub missing: Option<String>,
}

/// A file in the record directory that cannot be read as a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damaged {
    pub path: PathBuf,
    /// From the file name; `None` when the name is not a record name.
    pub order: Option<u128>,
    pub hash: Option<String>,
    pub why: String,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub records: Vec<Stored>,
    pub damaged: Vec<Damaged>,
}

#[derive(Deserialize)]
struct OnDisk {
    runtime: String,
    pass: bool,
    binary_sha256: Option<String>,
    fingerprint: OnDiskFingerprint,
    schema: Option<u32>,
    #[serde(default)]
    evidence_ids: Vec<String>,
    at: Option<String>,
    model: Option<OnDiskModel>,
    resolved: Option<OnDiskResolved>,
    hardware: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
struct OnDiskModel {
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct OnDiskResolved {
    profile: Option<String>,
    env: Option<serde_json::Map<String, serde_json::Value>>,
}

fn missing(r: &OnDisk) -> Option<String> {
    let resolved = r.resolved.as_ref();
    let mut out: Vec<&str> = [
        (r.schema == Some(RECORD_SCHEMA), "schema"),
        (r.at.is_some(), "at"),
        (
            r.model.as_ref().is_some_and(|m| m.sha256.is_some()),
            "model.sha256",
        ),
        (
            resolved.is_some_and(|x| x.profile.is_some() && x.env.is_some()),
            "resolved",
        ),
        (r.hardware.is_some(), "hardware"),
    ]
    .into_iter()
    .filter_map(|(there, what)| (!there).then_some(what))
    .collect();
    out.extend(
        REQUIRED_EVIDENCE
            .into_iter()
            .filter(|id| !r.evidence_ids.iter().any(|e| e == id)),
    );
    (!out.is_empty()).then(|| out.join(", "))
}

#[derive(Deserialize)]
struct OnDiskFingerprint {
    libs: OnDiskLibs,
}

#[derive(Deserialize)]
struct OnDiskLibs {
    value: Option<Vec<(String, String)>>,
}

fn name_parts(path: &Path) -> Option<(u128, String)> {
    let (order, hash) = path.file_stem()?.to_str()?.split_once('-')?;
    Some((order.parse().ok()?, hash.to_string()))
}

/// Every record file in `dir`. A directory that does not exist yet holds none.
pub fn scan(dir: &Path) -> std::io::Result<Scan> {
    let mut out = Scan::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let parts = name_parts(&path);
        let read = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<OnDisk>(&b).map_err(|e| e.to_string()));
        match (read, parts) {
            (Ok(r), Some((order, _))) => out.records.push(Stored {
                missing: missing(&r),
                path,
                order,
                runtime: r.runtime,
                pass: r.pass,
                build: r.binary_sha256.zip(r.fingerprint.libs.value).map(
                    |(server_sha256, libs)| Build {
                        server_sha256,
                        libs,
                    },
                ),
            }),
            (read, parts) => out.damaged.push(Damaged {
                order: parts.as_ref().map(|p| p.0),
                hash: parts.map(|p| p.1),
                why: read
                    .err()
                    .unwrap_or_else(|| "the file name is not a record name".into()),
                path,
            }),
        }
    }
    out.records.sort_by_key(|r| r.order);
    Ok(out)
}

/// Why a build has no pass that counts. Each says which case it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoPass {
    #[error(
        "no validation record matches the build that is there now; run `lazyllama runtime validate {runtime}`"
    )]
    NoRecord { runtime: String },
    #[error("the newest validation of this build failed ({}); run `lazyllama runtime validate {runtime}` again", path.display())]
    Failed { runtime: String, path: PathBuf },
    #[error("the validation record {} of this build is incomplete (missing {missing}); run `lazyllama runtime validate` again", path.display())]
    Incomplete { path: PathBuf, missing: String },
    #[error("a damaged record of this build is newer than its pass: {} ({why}); remove it or validate again", path.display())]
    Damaged { path: PathBuf, why: String },
}

/// The record that lets `runtime`'s `build` be promoted. The newest record of the build decides,
/// whatever runtime id it was made under, and the runtime's own newest one must be a pass too.
pub fn latest_passing(scan: &Scan, runtime: &str, build: &Build) -> Result<PathBuf, NoPass> {
    let of_build = || {
        scan.records
            .iter()
            .filter(|r| r.build.as_ref() == Some(build))
    };
    let failed = |path: &Path| NoPass::Failed {
        runtime: runtime.into(),
        path: path.into(),
    };
    let none = || NoPass::NoRecord {
        runtime: runtime.into(),
    };
    let newest = of_build().next_back().ok_or_else(none)?;
    if !newest.pass {
        return Err(failed(&newest.path));
    }
    let own = of_build()
        .rfind(|r| r.runtime == runtime)
        .ok_or_else(none)?;
    if !own.pass {
        return Err(failed(&own.path));
    }
    if let Some(missing) = &own.missing {
        return Err(NoPass::Incomplete {
            path: own.path.clone(),
            missing: missing.clone(),
        });
    }
    let hash = short_hash(&build.server_sha256);
    let spoiler = scan.damaged.iter().find(|d| {
        d.hash.as_deref() == Some(hash.as_str()) && d.order.is_some_and(|o| o > own.order)
    });
    match spoiler {
        Some(d) => Err(NoPass::Damaged {
            path: d.path.clone(),
            why: d.why.clone(),
        }),
        None => Ok(own.path.clone()),
    }
}

fn short_hash(sha: &str) -> String {
    sha.chars().take(NAME_HASH).collect()
}

/// Write one record to a new file of `dir`. The order number is the time, and always above
/// every record that is there, so a clock that went back cannot hide a later failure.
pub fn save(dir: &Path, binary_sha256: &str, record: &impl Serialize) -> std::io::Result<PathBuf> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let text = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(std::io::Error::other)?
        .as_nanos();
    let seen = scan(dir)?;
    let last = seen
        .records
        .iter()
        .map(|r| r.order)
        .chain(seen.damaged.iter().filter_map(|d| d.order))
        .max();
    let mut order = now.max(last.map_or(0, |o| o.saturating_add(1)));
    let tmp = dir.join(format!(".record.{}.{order}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let written = f.write_all(&text).and_then(|()| f.sync_all());
    let placed = written.and_then(|()| {
        loop {
            let name = format!("{order:0NAME_ORDER$}-{}.json", short_hash(binary_sha256));
            let path = dir.join(name);
            // a link fails when the name exists: a record is never overwritten
            match std::fs::hard_link(&tmp, &path) {
                Ok(()) => return Ok(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => order += 1,
                Err(e) => return Err(e),
            }
        }
    });
    let removed = std::fs::remove_file(&tmp);
    let path = placed?;
    removed?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(path)
}

/// Where a promotion notes the build that a target got, beside the validation records.
fn promotion_file(records: &Path, target: &str) -> PathBuf {
    records
        .with_file_name("promotion")
        .join(format!("{target}.json"))
}

/// The build that the last promotion gave `target`; `None` when none is noted or readable.
pub fn last_promoted(records: &Path, target: &str) -> Option<Build> {
    let bytes = std::fs::read(promotion_file(records, target)).ok()?;
    let v: OnDiskPromotion = serde_json::from_slice(&bytes).ok()?;
    Some(Build {
        server_sha256: v.server_sha256,
        libs: v.libs,
    })
}

pub fn note_promotion(records: &Path, target: &str, build: &Build) -> std::io::Result<()> {
    let path = promotion_file(records, target);
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let text = serde_json::to_string(&OnDiskPromotion {
        server_sha256: build.server_sha256.clone(),
        libs: build.libs.clone(),
    })
    .map_err(std::io::Error::other)?;
    super::config_files::write_atomic(&path, &text)
}

#[derive(Serialize, Deserialize)]
struct OnDiskPromotion {
    server_sha256: String,
    libs: Vec<(String, String)>,
}
