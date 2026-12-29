#![allow(clippy::unwrap_used, clippy::expect_used)] // tests may unwrap: a panic is the failure signal
//! `examples/runtimes/build-codacus.sh` run dry: `git` and `cmake` are stubs on a temporary
//! `PATH` and `HOME` is a temporary directory. Nothing is fetched or built.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/runtimes/build-codacus.sh")
}

fn stub(dir: &Path, name: &str, body: &str) {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/usr/bin/env bash\nset -eu\n{body}")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub(
            &bin,
            "git",
            r#"echo "git $*" >> "$LOG"
case "$*" in
  *"worktree add"*) mkdir -p "${@: -2:1}"; : > "${@: -2:1}/.git" ;;
  clone*) mkdir -p "${@: -1}/.git" ;;
  *rev-parse*) cat "$COMMIT" ;;
esac
"#,
        );
        stub(
            &bin,
            "cmake",
            r#"echo "cmake $*" >> "$LOG"
[[ -z "${FAIL_BUILD:-}" || "$1" != --build ]] || exit 1
if [[ "$1" == --build ]]; then
  mkdir -p "$2/bin"
  : > "$2/bin/llama-server"
fi
"#,
        );
        std::fs::write(dir.path().join("commit"), "abc123def456\n").unwrap();
        Rig { dir }
    }

    fn testing(&self) -> PathBuf {
        self.dir.path().join("home/ai-runtimes/codacus-testing")
    }

    fn run(&self, fail: bool) -> Output {
        let d = self.dir.path();
        let path = format!(
            "{}:{}",
            d.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut c = Command::new("bash");
        c.arg(script())
            .env_clear()
            .env("PATH", path)
            .env("HOME", d.join("home"))
            .env("LOG", d.join("log"))
            .env("COMMIT", d.join("commit"));
        if fail {
            c.env("FAIL_BUILD", "1");
        }
        c.output().unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }

    fn clear_log(&self) {
        std::fs::write(self.dir.path().join("log"), "").unwrap();
    }
}

/// Verifies: REQ-RT-011/AC1
#[test]
fn each_commit_gets_a_build_directory_that_is_never_built_again() {
    let r = Rig::new();
    let build = r.testing().join("build-abc123def456");

    let o = r.run(true);
    assert!(!o.status.success(), "a failed build must fail");
    assert!(!build.join(".lazyllama-build-complete").exists());

    // no marker: the same build is continued, in the tree that is there
    r.clear_log();
    let o = r.run(false);
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(build.join(".lazyllama-build-complete").exists());
    assert!(!r.testing().join("build").exists());
    let log = r.log();
    // the shared checkout stays where it is: each commit has a tree of its own
    assert!(
        !log.contains("checkout") && !log.contains("worktree add"),
        "{log}"
    );
    let tree = r.testing().join("src-abc123def456");
    assert!(
        log.contains(&format!("cmake -S {} -B", tree.display())),
        "{log}"
    );
    for line in [
        format!("server = \"{}/bin/llama-server\"", build.display()),
        format!("bench = \"{}/bin/llama-bench\"", build.display()),
        format!("moe_trace = \"{}/bin/llama-moe-trace\"", build.display()),
        format!(
            "root = \"{}\"",
            r.testing().join("src-abc123def456").display()
        ),
        "runtime validate".to_string(),
        "runtime promote".to_string(),
    ] {
        assert!(out.contains(&line), "{line} missing:\n{out}");
    }

    // with the marker: a message, and neither a checkout nor a build
    r.clear_log();
    let o = r.run(false);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(err.contains("already built"), "{err}");
    let log = r.log();
    assert!(
        !log.contains("cmake") && !log.contains("checkout") && !log.contains("worktree"),
        "{log}"
    );

    // another commit gets its own directory, and the first one stays
    std::fs::write(r.dir.path().join("commit"), "0123456789ab\n").unwrap();
    assert!(r.run(false).status.success());
    assert!(r.testing().join("build-0123456789ab").exists());
    assert!(build.join("bin/llama-server").exists());
    assert!(r.testing().join("src-0123456789ab/.git").exists());
    let log = r.log();
    let added = format!(
        "worktree add --detach {} FETCH_HEAD",
        r.testing().join("src-0123456789ab").display()
    );
    assert!(log.contains(&added), "{log}");
}

/// Verifies: REQ-RT-011/AC1
#[test]
fn the_script_parses() {
    let o = Command::new("bash")
        .arg("-n")
        .arg(script())
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}
