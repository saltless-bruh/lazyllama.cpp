//! Git facts of a runtime's source tree, read from the files of its `.git` (REQ-RT-006). No
//! `git` process runs and nothing is written (INV-12). A fact that cannot be read is `None`
//! with the reason, and a credential in a remote URL is dropped before it is stored.
use super::fingerprint::Sourced;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The most that is read from any file of a `.git`: HEAD, config, packed-refs, a loose ref and
/// the `.git` file are all small, so a larger file is refused and not read whole.
const MAX_GIT_FILE_BYTES: u64 = 8 << 20;

#[derive(Debug, thiserror::Error)]
enum GitError {
    #[error("{} cannot be read: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is not a git file that points to a gitdir", .0.display())]
    BadGitFile(PathBuf),
    #[error("{} is not a regular file, so it is not read", .0.display())]
    NotRegular(PathBuf),
    #[error("{} is larger than {MAX_GIT_FILE_BYTES} bytes, so it is not read", .0.display())]
    TooLarge(PathBuf),
    #[error("{} is not a directory", .0.display())]
    NotDir(PathBuf),
    #[error("ref name {0:?} is not under refs/ (no .., no leading /), so it is not followed")]
    BadRef(String),
    #[error("HEAD ({}) holds neither a ref nor a commit", .0.display())]
    BadHead(PathBuf),
    #[error("{ref_name} is in no loose ref file and not in packed-refs under {}", dir.display())]
    NoRef { ref_name: String, dir: PathBuf },
    #[error("{} has no [remote \"origin\"] url", .0.display())]
    NoOrigin(PathBuf),
}

pub(super) struct GitFacts {
    pub repository: Sourced<String>,
    pub branch: Sourced<String>,
    pub commit: Sourced<String>,
}

/// What the runtime definition itself says (`repository`, `branch`), used only when the tree
/// gives no answer.
pub(super) struct Declared<'a> {
    pub id: &'a str,
    pub repository: Option<&'a str>,
    pub branch: Option<&'a str>,
}

fn found(v: String, src: String) -> Sourced<String> {
    Sourced {
        value: Some(v),
        source: src,
    }
}

fn unknown(why: String) -> Sourced<String> {
    Sourced {
        value: None,
        source: why,
    }
}

/// Read a regular file of at most `MAX_GIT_FILE_BYTES`. A device, a FIFO or a symlink loop is
/// never opened for reading: the type is checked first, and the read is capped.
fn read(path: &Path) -> Result<String, GitError> {
    let fail = |source| GitError::Read {
        path: path.to_path_buf(),
        source,
    };
    let meta = std::fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(GitError::NotRegular(path.to_path_buf()));
    }
    if meta.len() > MAX_GIT_FILE_BYTES {
        return Err(GitError::TooLarge(path.to_path_buf()));
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(fail)?
        .take(MAX_GIT_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(fail)?;
    if text.len() as u64 > MAX_GIT_FILE_BYTES {
        return Err(GitError::TooLarge(path.to_path_buf()));
    }
    Ok(text)
}

fn dir(path: PathBuf) -> Result<PathBuf, GitError> {
    if path.is_dir() {
        Ok(path)
    } else {
        Err(GitError::NotDir(path))
    }
}

/// A ref name that stays under `refs/`: no `..`, no `.`, no empty part, no leading `/`, no NUL.
fn checked_ref(name: &str) -> Result<&str, GitError> {
    let ok = name.starts_with("refs/")
        && !name.contains('\0')
        && name
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..");
    if ok {
        Ok(name)
    } else {
        Err(GitError::BadRef(name.to_string()))
    }
}

/// Remove the userinfo of a remote URL: `https://user:tok@host/p` gives `https://host/p`, and
/// `user:tok@host:org/r` gives `host:org/r`. Userinfo ends at the LAST `@`, so a password with
/// an `@` is removed whole. A `/` before that `@` makes the split unsure (a password with a
/// `/`, or an `@` in the path): then there is no answer, and the URL is not stored (INV-18).
pub(super) fn strip_userinfo(url: &str) -> Option<String> {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (Some(s), r),
        None => (None, url),
    };
    let tail = match rest.rfind('@') {
        None => rest,
        Some(at) if rest[..at].contains('/') || rest[at + 1..].is_empty() => return None,
        Some(at) => &rest[at + 1..],
    };
    Some(match scheme {
        Some(s) => format!("{s}://{tail}"),
        None => tail.to_string(),
    })
}

const WITHHELD: &str = "repository URL not parsed; withheld";

fn is_commit(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<root>/.git` is a directory, or a file `gitdir: <path>` (a worktree).
fn git_dir(root: &Path) -> Result<PathBuf, GitError> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Ok(dot);
    }
    let text = read(&dot)?;
    let target = text
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .ok_or_else(|| GitError::BadGitFile(dot.clone()))?;
    dir(root.join(target)) // an absolute target replaces the root in `join`
}

/// The directory that holds refs, packed-refs and config: a worktree names it in `commondir`.
fn common_dir(git: &Path) -> Result<PathBuf, GitError> {
    match std::fs::symlink_metadata(git.join("commondir")) {
        Ok(_) => dir(git.join(read(&git.join("commondir"))?.trim())),
        Err(_) => Ok(git.to_path_buf()),
    }
}

fn resolve_ref(git: &Path, common: &Path, name: &str) -> Result<(String, PathBuf), GitError> {
    let name = checked_ref(name)?;
    for dir in [git, common] {
        let loose = dir.join(name);
        if let Ok(t) = read(&loose) {
            let sha = t.trim();
            if is_commit(sha) {
                return Ok((sha.to_string(), loose));
            }
        }
    }
    let packed = common.join("packed-refs");
    if let Ok(t) = read(&packed) {
        let hit = t
            .lines()
            .filter(|l| !l.starts_with(['#', '^']))
            .filter_map(|l| l.split_once(' '))
            .find(|(sha, r)| *r == name && is_commit(sha));
        if let Some((sha, _)) = hit {
            return Ok((sha.to_string(), packed));
        }
    }
    Err(GitError::NoRef {
        ref_name: name.to_string(),
        dir: common.to_path_buf(),
    })
}

/// The url of `[remote "origin"]` in a git config file.
fn origin_url(config: &Path) -> Result<String, GitError> {
    let text = read(config)?;
    let mut in_origin = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "url"
        {
            return Ok(v.trim().to_string());
        }
    }
    Err(GitError::NoOrigin(config.to_path_buf()))
}

struct Head {
    branch: Sourced<String>,
    commit: Sourced<String>,
}

fn head(git: &Path, common: &Path) -> Result<Head, GitError> {
    let head_path = git.join("HEAD");
    let text = read(&head_path)?;
    let text = text.trim();
    if let Some(name) = text.strip_prefix("ref:").map(str::trim) {
        let (sha, from) = resolve_ref(git, common, name)?;
        let branch = match name.strip_prefix("refs/heads/") {
            Some(b) => found(b.to_string(), format!("{} ({name})", head_path.display())),
            None => unknown(format!("HEAD points to {name}, which is not a branch")),
        };
        let src = if from.ends_with("packed-refs") {
            format!("{} ({name})", from.display())
        } else {
            from.display().to_string()
        };
        return Ok(Head {
            branch,
            commit: found(sha, src),
        });
    }
    if is_commit(text) {
        return Ok(Head {
            branch: unknown(format!("HEAD is detached ({})", head_path.display())),
            commit: found(text.to_string(), head_path.display().to_string()),
        });
    }
    Err(GitError::BadHead(head_path))
}

/// A remote URL for the record: userinfo removed, or withheld when it cannot be parsed.
fn clean_url(url: &str, source: String) -> Sourced<String> {
    match strip_userinfo(url) {
        Some(u) => found(u, source),
        None => unknown(WITHHELD.to_string()),
    }
}

/// The commit that the binary names in `--version`: `version: 9105 (8cef8201a)`.
fn reported_commit(version: &str) -> Option<&str> {
    let line = version
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("version:"))?;
    let hash = line.rsplit_once('(')?.1.split(')').next()?;
    // git abbreviates to seven digits or more; `unknown` and a bare number are no commit
    (hash.len() >= 7 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
}

/// The tree may have moved on since the build: the commit in the binary's own `--version` text
/// is checked against it, and wins where they differ (REQ-RT-006, INV-18). A branch that was
/// read from a tree that disagrees says nothing about the binary.
pub(super) fn cross_check(
    git: GitFacts,
    version: Option<&str>,
    declared: &Declared<'_>,
) -> GitFacts {
    let reported = version.and_then(reported_commit);
    let GitFacts {
        repository,
        mut branch,
        mut commit,
    } = git;
    let src = commit.source;
    commit.source = match (commit.value.as_deref(), reported) {
        (Some(tree), Some(bin)) if tree.starts_with(&bin.to_ascii_lowercase()) => {
            format!("{src}; the binary's --version confirms it ({bin})")
        }
        (Some(tree), Some(bin)) => {
            let why = format!(
                "the binary's --version says {bin}; the git tree ({src}) says {tree}, \
                 which disagrees"
            );
            branch = match declared.branch {
                Some(b) => found(
                    b.to_string(),
                    format!("config: runtimes.{}.branch", declared.id),
                ),
                None => unknown(format!(
                    "the checkout disagrees with the binary ({bin} is not {tree})"
                )),
            };
            commit.value = Some(bin.to_string());
            why
        }
        (Some(_), None) => format!("{src}; the binary's --version did not confirm it"),
        (None, Some(bin)) => format!(
            "{src}; the binary's --version reports {bin}, which is not taken as the commit \
             without a readable git tree"
        ),
        (None, None) => src,
    };
    GitFacts {
        repository,
        branch,
        commit,
    }
}

/// The commit and branch of the tree at `root` as they are now, for a cache to compare.
pub(super) fn head_now(root: Option<&Path>) -> (Option<String>, Option<String>) {
    let none = Declared {
        id: "",
        repository: None,
        branch: None,
    };
    let facts = read_facts(root, &none);
    (facts.commit.value, facts.branch.value)
}

/// The facts of the tree at `root`; `declared` fills only what a missing tree leaves open.
pub(super) fn read_facts(root: Option<&Path>, declared: &Declared<'_>) -> GitFacts {
    let from_config = |why: String| GitFacts {
        repository: match declared.repository {
            Some(u) => clean_url(u, format!("config: runtimes.{}.repository", declared.id)),
            None => unknown(why.clone()),
        },
        branch: match declared.branch {
            Some(b) => found(
                b.to_string(),
                format!("config: runtimes.{}.branch", declared.id),
            ),
            None => unknown(why.clone()),
        },
        commit: unknown(why),
    };
    let Some(root) = root else {
        return from_config("the runtime has no root configured, so no git tree is read".into());
    };
    let dirs = git_dir(root).and_then(|git| Ok((common_dir(&git)?, git)));
    let (common, git) = match dirs {
        Ok(d) => d,
        Err(e) => return from_config(format!("git facts of root {}: {e}", root.display())),
    };
    let config = common.join("config");
    let repository = match origin_url(&config) {
        Ok(u) => clean_url(&u, format!("{} [remote \"origin\"] url", config.display())),
        Err(e) => from_config(e.to_string()).repository,
    };
    match head(&git, &common) {
        Ok(h) => GitFacts {
            repository,
            branch: h.branch,
            commit: h.commit,
        },
        Err(e) => GitFacts {
            repository,
            branch: unknown(e.to_string()),
            commit: unknown(e.to_string()),
        },
    }
}
