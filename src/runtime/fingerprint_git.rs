//! Git facts of a runtime's source tree, read from the files of its `.git` (REQ-RT-006). No
//! `git` process runs and nothing is written (INV-12). A fact that cannot be read is `None`
//! with the reason, and a credential in a remote URL is dropped before it is stored.
use super::fingerprint::Sourced;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
enum GitError {
    #[error("{} cannot be read: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is not a git file that points to a gitdir", .0.display())]
    BadGitFile(PathBuf),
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

fn read(path: &Path) -> Result<String, GitError> {
    std::fs::read_to_string(path).map_err(|source| GitError::Read {
        path: path.to_path_buf(),
        source,
    })
}

/// `scheme://user:token@host/path` gives `scheme://host/path`.
pub(super) fn strip_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}://{host}{tail}")
}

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
    Ok(root.join(target)) // an absolute target replaces the root in `join`
}

/// The directory that holds refs, packed-refs and config: a worktree names it in `commondir`.
fn common_dir(git: &Path) -> PathBuf {
    match std::fs::read_to_string(git.join("commondir")) {
        Ok(t) => git.join(t.trim()),
        Err(_) => git.to_path_buf(),
    }
}

fn resolve_ref(git: &Path, common: &Path, name: &str) -> Result<(String, PathBuf), GitError> {
    for dir in [git, common] {
        let loose = dir.join(name);
        if let Ok(t) = std::fs::read_to_string(&loose) {
            let sha = t.trim();
            if is_commit(sha) {
                return Ok((sha.to_string(), loose));
            }
        }
    }
    let packed = common.join("packed-refs");
    if let Ok(t) = std::fs::read_to_string(&packed) {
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

/// The facts of the tree at `root`; `declared` fills only what a missing tree leaves open.
pub(super) fn read_facts(root: Option<&Path>, declared: &Declared<'_>) -> GitFacts {
    let from_config = |what: &str, v: Option<&str>, why: String| match v {
        Some(v) => found(
            v.to_string(),
            format!("config: runtimes.{}.{what}", declared.id),
        ),
        None => unknown(why),
    };
    let declared_repo = declared.repository.map(strip_userinfo);
    let Some(root) = root else {
        let why = "the runtime has no root configured, so no git tree is read".to_string();
        return GitFacts {
            repository: from_config("repository", declared_repo.as_deref(), why.clone()),
            branch: from_config("branch", declared.branch, why.clone()),
            commit: unknown(why),
        };
    };
    let tree = git_dir(root).and_then(|git| {
        let common = common_dir(&git);
        let h = head(&git, &common)?;
        Ok((common, h))
    });
    let (common, head) = match tree {
        Ok(t) => t,
        Err(e) => {
            let why = format!("git facts of root {}: {e}", root.display());
            return GitFacts {
                repository: from_config("repository", declared_repo.as_deref(), why.clone()),
                branch: from_config("branch", declared.branch, why.clone()),
                commit: unknown(why),
            };
        }
    };
    let config = common.join("config");
    let repository = match origin_url(&config) {
        Ok(u) => found(
            strip_userinfo(&u),
            format!("{} [remote \"origin\"] url", config.display()),
        ),
        Err(e) => from_config("repository", declared_repo.as_deref(), e.to_string()),
    };
    GitFacts {
        repository,
        branch: head.branch,
        commit: head.commit,
    }
}
