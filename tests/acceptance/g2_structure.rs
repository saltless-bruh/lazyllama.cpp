//! G2 row 2: structural checks for the Phase 2 extraction (REQ-ARCH-001, REQ-ARCH-004).
//!
//! These tests read repository files and run `cargo clippy`; they never start the binary.
//! G2 row 3 (behavior preserved, REQ-ARCH-007) is `docs/specs/vnext/tools/preserve_tests.py`,
//! run by `scripts/gate.sh G2` and self-tested by `test_preserve_tests.py`.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `arch.main_rs_max_lines` (requirements §6).
const MAIN_RS_MAX_LINES: usize = 150;
/// `arch.fn_max_lines` (requirements §6).
const FN_MAX_LINES: i64 = 100;

fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn toml_file(rel: &str) -> toml::Table {
    read(rel)
        .parse::<toml::Table>()
        .unwrap_or_else(|e| panic!("parse {rel}: {e}"))
}

/// Verifies: REQ-ARCH-001/AC1
///
/// `src/main.rs` has at most `arch.main_rs_max_lines` (150) lines, counted as `wc -l` does.
#[test]
fn main_rs_has_at_most_150_lines() {
    let text = read("src/main.rs");
    let lines = text.bytes().filter(|&b| b == b'\n').count();
    assert!(
        lines <= MAIN_RS_MAX_LINES,
        "src/main.rs has {lines} lines; arch.main_rs_max_lines is {MAIN_RS_MAX_LINES} (REQ-ARCH-001/AC1)"
    );
}

/// The level configured for `clippy::too_many_lines` in a `[lints.clippy]`-shaped table:
/// `too_many_lines = "deny"` or `too_many_lines = { level = "deny", priority = n }`.
fn lint_level(clippy: Option<&toml::Value>) -> Option<String> {
    let v = clippy?.get("too_many_lines")?;
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Table(t) => t.get("level")?.as_str().map(str::to_owned),
        _ => None,
    }
}

/// Verifies: REQ-ARCH-004/AC1
///
/// The configuration half: `clippy.toml` sets `too-many-lines-threshold = 100`, and the package's
/// lint table denies `clippy::too_many_lines`, either directly in `[lints.clippy]` or through
/// `[lints] workspace = true` and `[workspace.lints.clippy]`.
#[test]
fn clippy_config_sets_threshold_100_and_denies_too_many_lines() {
    let mut problems = Vec::new();

    let clippy = toml_file("clippy.toml");
    match clippy
        .get("too-many-lines-threshold")
        .and_then(toml::Value::as_integer)
    {
        Some(FN_MAX_LINES) => {}
        other => problems.push(format!(
            "clippy.toml: too-many-lines-threshold is {other:?}, expected {FN_MAX_LINES}"
        )),
    }

    let cargo = toml_file("Cargo.toml");
    let lints = cargo.get("lints");
    let own = lint_level(lints.and_then(|l| l.get("clippy")));
    let inherits = lints
        .and_then(|l| l.get("workspace"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let workspace = lint_level(
        cargo
            .get("workspace")
            .and_then(|w| w.get("lints"))
            .and_then(|l| l.get("clippy")),
    );
    let effective = if inherits {
        workspace.clone()
    } else {
        own.clone()
    };
    if effective.as_deref() != Some("deny") {
        problems.push(format!(
            "Cargo.toml: clippy::too_many_lines is not denied for the package \
             ([lints] workspace = {inherits}; [lints.clippy] level {own:?}; \
             [workspace.lints.clippy] level {workspace:?})"
        ));
    }

    assert!(
        problems.is_empty(),
        "REQ-ARCH-004/AC1:\n{}",
        problems.join("\n")
    );
}

/// Verifies: REQ-ARCH-004/AC1
///
/// The enforcement half: clippy over the library and binary targets of the `saltnitor` package
/// (not tests, not the acceptance target, not `tools/fake-llama-server`) with
/// `clippy::too_many_lines` at deny succeeds. It runs in its own target directory so it never
/// waits on the build lock of the `cargo test` that runs it.
#[test]
fn clippy_with_too_many_lines_denied_passes_on_lib_and_bins() {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target: PathBuf = repo().join("target").join("g2-structure-clippy");
    let out = Command::new(cargo)
        .current_dir(repo())
        .env("CARGO_TARGET_DIR", &target)
        .args([
            "clippy",
            "--package",
            "saltnitor",
            "--lib",
            "--bins",
            "--locked",
            "--",
            "-D",
            "clippy::too_many_lines",
        ])
        .output()
        .expect("spawn cargo clippy");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        return;
    }
    // Keep the verdict readable: each offending function and where it is.
    let mut offenders = Vec::new();
    let mut lines = stderr.lines().peekable();
    while let Some(line) = lines.next() {
        if line.contains("too many lines") {
            let at = lines.peek().map(|l| l.trim()).unwrap_or_default();
            offenders.push(format!("{} {}", line.trim(), at));
        }
    }
    let detail = if offenders.is_empty() {
        stderr
            .chars()
            .rev()
            .take(4000)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    } else {
        offenders.join("\n")
    };
    panic!(
        "cargo clippy --lib --bins -- -D clippy::too_many_lines failed ({}), \
         threshold {FN_MAX_LINES} (REQ-ARCH-004/AC1):\n{detail}",
        out.status
    );
}
