# Phase 2 — Module Extraction Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Split `src/main.rs` (1 151 lines), `src/ui.rs` (1 353), `src/control_api.rs` (1 644) and friends into small, plainly named modules — one folder per TUI screen — with behavior, tests and snapshots unchanged.

**Architecture:** Pure moves first, then splits. Non-UI work moves into `config/`, `proxy/`, `model/`, `telemetry/`, `service/`, `process/`. The TUI becomes `tui/` with one folder per mode (keys + panel), one `Action` enum and one `dispatch.rs` that is the only TUI file allowed to cause side effects. `main.rs` parses flags and calls `startup::run`. Old module paths that tests import stay as one-line `pub use` shims. CI rules (`tui-boundary`, `file-size`, `vague-name`) stop regressions.

**Tech Stack:** Rust 2024 (toolchain 1.95.0), tokio, axum, ratatui + crossterm, insta 1.48, bash (`scripts/check-invariants.sh`), Python (`docs/specs/vnext/tools/`).

**Spec:** `docs/superpowers/specs/2026-11-06-phase2-extraction-design.md` (approved 2026-12-03) and the Phase 2 block of `docs/specs/vnext/tasks.md` (r2.6). Read both.

## Global Constraints

- **Entry gate:** T2.0 (the independent author's G2 checks, branch `p2/acceptance`) must be merged into `vnext` before Task 1 starts. Never edit what T2.0 wrote.
- **No test changes (REQ-ARCH-007/AC1):** no existing test's name, attributes, assertions, expected values or literals change; no `.snap` file changes, is renamed or is added. A test body may only move, and its paths/`use` lines may change. New tests are allowed.
- **Run after every task:** `python3 docs/specs/vnext/tools/preserve_tests.py v0.2.0 HEAD` (G2 row 3, written by T2.0) must pass, and `git status --porcelain src/snapshots` must print nothing and no `*.snap.new` file may exist. `scripts/gate.sh G2` shows the full row table; rows 2 and 4a are expected red until Tasks 8 and 5.
- **Moving tests without reformatting them:** `preserve_tests.py` tolerates formatting, but not rustfmt wrapping a match arm in braces, and it cannot tell `std::fs::read` from `tokio::fs::read` (see `tests/acceptance/README.md`). If a move changes a test's nesting depth and rustfmt rewrites its body so the check fails, keep the test at its original nesting (an inline `mod tests { … }`) instead of editing the body.
- **Standard Verification** (CLAUDE.md §3) green after every task: `cargo build --locked`, `cargo test --all --locked`, `cargo fmt --all --check`, `cargo clippy --all-targets --all-features --locked -- -D warnings`, `python3 docs/specs/vnext/tools/spec_lint.py`, `scripts/check-invariants.sh`, `scripts/test-check-invariants.sh`.
- **Integration and acceptance tests are not edited.** Every path they import keeps resolving: `saltnitor::{app, auth, config_v1, control_api, error, events, gpu, hotswap, interrogate, proc_keys, process, proxy_stream, systemctl}`. When a module moves, the old file becomes a shim whose first line is `//! Moved to crate::<new::path>; this re-export keeps existing imports working.` followed by `pub use crate::<new::path>::*;` (or a named list).
- **Limits:** `src/main.rs` ≤ 150 lines; no function > 100 lines (`clippy::too_many_lines`, threshold already in `clippy.toml`); no `src/**/*.rs` file > 400 lines before its first column-0 `#[cfg(test)]`; files named `tests.rs` are exempt.
- **Banned file/module names:** `utils`, `util`, `helpers`, `helper`, `common`, `misc`, `manager`, `stuff`, `shared`.
- **No behavior change:** same log lines (byte-for-byte text), same key bindings and precedence, same routes, same config keys, same `Event` channel as the only path to the UI.
- **Dependencies:** only `thiserror` (Task 9, 2.x as in `Cargo.lock`) may be added. Anything else stops for the operator.
- **Live system read-only** (CLAUDE.md §8). D1 uses a temp `router_ini`.
- **Commits:** one task (or sub-task) per commit, message `T2.<n>: <what>` with trailers `Task: T2.<n>` and `Refs: <REQ ids>`; end with the implementing model's `Co-Authored-By` line. Tick the task box in `docs/specs/vnext/tasks.md` and append a `docs/specs/vnext/PROGRESS.md` line in the task's last commit. Push `vnext` after each task; CI must be green.
- **Subagents:** Sonnet or Haiku only (operator rule).

## Review Focus

1. **Key precedence.** With an inspector open, `X` arms SIGKILL; with nothing open, `X` stops the service. `q` closes the help/inspector before it quits the app. Splitting keys by mode must keep the exact order: pending kill confirm → inspectors → tuner → console (hot-swap deck vs input line) → help → search → dashboard. Pinned by Task 7b's `route_key_*` tests.
2. **Port audit text when `sh -c` goes away.** `ss` output must map to the same four strings (`OFFLINE (Daemon Down)`, `SECURE (llama-server bound)`, `BLOCKED BY [<name>]`, `AUDIT ERROR`). Pinned by Task 4's `port_status_*` tests.
3. **Preflight on odd `PATH`s.** Replacing `sh -c "command -v …"` with a Rust `PATH` search must still say "missing" for a non-executable file, an empty `PATH` entry, and an unset `PATH`. Pinned by Task 5's `find_in_path_*` tests.
4. **CPU-only host.** Moving the GPU probe to `tokio::process` must keep "no NVIDIA GPU" as `n/a` with the same log note, not `0` and not a crash, when `nvidia-smi` is missing. Pinned by Task 4's `probe_missing_binary_is_not_installed` test.
5. **Terminal restore.** Moving terminal setup into `tui::run` must still leave raw mode and the alternate screen on every exit path (quit, error return, panic hook). No automated test; the Task 8 reviewer compares each exit path against `v0.2.0` `src/main.rs` and D1 exercises quit.

---

### Task 1: Guards and library skeleton (T2.1)

**Files:**
- Modify: `scripts/check-invariants.sh` (three rules + `FIX` entries)
- Modify: `scripts/test-check-invariants.sh` (planted cases)
- Modify: `scripts/invariants-baseline.txt` (current oversized files)
- Create: `src/config/mod.rs`, `src/proxy/mod.rs`, `src/model/mod.rs`, `src/telemetry/mod.rs`, `src/service/mod.rs`, `src/tui/mod.rs` — each a single `//!` line saying what will live there
- Modify: `src/lib.rs` (declare the six modules; `process` and `error` already exist)

**Interfaces:**
- Produces: rule ids `tui-boundary`, `file-size`, `vague-name` in the `RULE <id> <file>:<line>:` output format the script already uses; empty modules `crate::{config, proxy, model, telemetry, service, tui}`.

- [ ] **Step 1: Write the failing self-test cases** in `scripts/test-check-invariants.sh`, using the existing `check` helper and building planted text from pieces as the file already does:

```bash
mkdir -p src/tui/modes/demo
check tui-boundary 'fn f() { let _ = reqwest::Client::new(); }' src/tui/modes/demo/keys.rs
check tui-boundary 'fn f() { let _ = tokio::process::Command::new("x"); }' src/tui/modes/demo/panel.rs
check tui-boundary 'fn f(t: &T) { let _ = crate::process::terminate(t, d); }' src/tui/modes/demo/keys.rs
check vague-name   '//! x' src/proxy/helpers.rs
check vague-name   '//! x' src/tui/common.rs
check file-size    "$(yes '// filler' | head -401)" src/model/big.rs
```

plus three quiet cases that must **not** fire: `use crate::process::{ProcessInfo, Target};` in `src/tui/modes/demo/panel.rs`; `reqwest::Client::new()` in `src/tui/dispatch.rs`; a 401-line `src/model/tests.rs`.

- [ ] **Step 2: Run it** — `scripts/test-check-invariants.sh` → FAIL lines for `tui-boundary`, `vague-name`, `file-size` ("did not fire").

- [ ] **Step 3: Implement the rules in `scripts/check-invariants.sh`.**
  - `tui-boundary`: `scan tui-boundary '<pattern>' 'src/tui/' ':!src/tui/dispatch.rs'` where the pattern matches `reqwest::`, `std::process::Command`, `tokio::process`, `rustix::process::kill`, `pidfd_send_signal`, `nix::sys::signal`, and calls (`\(`) of `process::(terminate|terminate_guarded|kill|kill_guarded|runtime_tree)`, `service::[a-z_:]+::(run|run_and_report|apply|spawn_[a-z_]+)`, `model::(hotswap|interrogate)::[a-z_]+\(`, `\.ensure\(`. Keep the function list as a commented bash array next to the rule. Type imports stay allowed.
  - `vague-name`: list tracked `src/**/*.rs` and `src/**/` dirs whose stem is in the banned list; one hit per file at line 1.
  - `file-size`: for each tracked `src/**/*.rs` not named `tests.rs`, count lines before the first line matching `^#\[cfg\(test\)\]`; over 400 → hit at `<file>:1`. Line 1 keeps the ratchet key stable while the file shrinks.
  - `FIX` texts: `tui-boundary` → "return an Action from the mode's keys.rs and do the work in src/tui/dispatch.rs (design §4)"; `file-size` → "split the file by responsibility; 400 lines before #[cfg(test)] is the cap (design §5)"; `vague-name` → "name the file for what it does (design §2 anti-goals)".

- [ ] **Step 4: Seed the ratchet.** Append to `scripts/invariants-baseline.txt` one `file-size<TAB><file>:1` line for each current offender — expected: `src/main.rs`, `src/ui.rs`, `src/control_api.rs`, `src/config_v1.rs`, `src/process.rs`, `src/app.rs`. Run `scripts/check-invariants.sh` → exit 0.

- [ ] **Step 5: Create the six module files and declare them in `src/lib.rs`** (alphabetical with the existing list).

- [ ] **Step 6: Verify** — `scripts/test-check-invariants.sh` → every line `ok:`; Standard Verification green; behavior-diff script passes.

- [ ] **Step 7: Commit** — `T2.1: library skeleton and structure guards (tui-boundary, file-size, vague-name)`, `Refs: REQ-ARCH-002, REQ-ARCH-003`.

---

### Task 2: Extract configuration (T2.2)

**Files:**
- Create: `src/config/schema.rs` (`ConfigV1`, `Timeouts`, `ProcessCfg`, `ProfileV1`, `Source`, `Loaded`, their `impl Default`/`label`)
- Create: `src/config/loader.rs` (`resolve_path`, `load`, `parse`, `expand_path`, `validate_key_file`, `resolve_control_token`, `client_bearer`)
- Create: `src/config/validation.rs` (`validate`, `toml_error`, `is_secret_key`, `type_name`, `join`, `closest`, `edit_distance`, `ConfigError` + its `Display`)
- Modify: `src/config/mod.rs` (`pub use` every public item of the three files; the `Env` alias too)
- Replace: `src/config_v1.rs` with the shim → `crate::config`
- Move: the `#[cfg(test)] mod tests` of `config_v1.rs`, each test into the file holding the function it exercises (bodies unchanged; shared helpers like `env()` go with the tests that use them, duplicated only if two files need them — duplicated *helpers* are not tests and may exist twice)

**Interfaces:**
- Produces: `crate::config::{ConfigV1, ProfileV1, Timeouts, ProcessCfg, ConfigError, Source, Loaded, load, parse, resolve_path, expand_path, validate_key_file, resolve_control_token, client_bearer}` — same signatures as `config_v1` today. `main.rs` and every other `src/` file import from `crate::config`, not `config_v1`.

- [ ] **Step 1: Move** the items listed above, fix visibility (`pub(crate)` for helpers that cross files), point `src/` imports at `crate::config`.
- [ ] **Step 2: Verify** — Standard Verification; behavior-diff script passes; `grep -n "struct\|enum" src/main.rs` shows only `Cli`.
- [ ] **Step 3: Shrink the ratchet** — remove the `file-size … src/config_v1.rs:1` baseline line (the shim is tiny); `scripts/check-invariants.sh` exit 0.
- [ ] **Step 4: Commit** — `T2.2: extract configuration into config/{schema,loader,validation}`, `Refs: REQ-ARCH-003, REQ-ARCH-007`.

---

### Task 3: Extract proxy/API, oracle, and model clients (T2.3)

**Files:**
- Move: `src/auth.rs` → `src/proxy/auth.rs`; `src/proxy_stream.rs` → `src/proxy/streaming.rs`; shims at both old paths
- Create from `src/control_api.rs`:
  - `src/proxy/mod.rs`: `ProfileMeta`, `ControlApi` (+ `new`, `limits`, `allow_query_token`, `infer_endpoint`, `log`)
  - `src/proxy/ensure.rs`: `router_loaded`, `warm_load` (method), `ensure`, `status`, `ProgressSink`, `Stage`, `EnsureRequest`, `EnsureResponse`, `StatusOut`, `EnsureOutcome`
  - `src/proxy/envelope.rs`: `EnvelopeJson`, `EnvelopeQuery`, `json_rejection`, `with_request_id`, `oracle_rejected`
  - `src/proxy/routes.rs`: `HANDLER_PATHS`, `handler_for`, `router`, `serve`, `h_ensure`, `h_ensure_stream`
  - `src/proxy/openai.rs`: `h_chat`, `h_models`, `h_not_supported`
  - `src/proxy/health.rs`: `h_health`, `h_status`
  - `src/model/oracle.rs`: `oracle` (as a free fn taking `&ControlApi` or as a method in an `impl` — implementer's choice), `OomInfo`, `estimate_footprint`, `parse_params_b`, `parse_bpw`, `round1`, `basename`
  - `src/telemetry/system.rs`: `total_ram_gb`, `free_ram_gb`, `meminfo_kb`
  - `src/telemetry/nvidia_smi.rs`: `nvidia_query`, `vram_total_gb`, `vram_used_gb`
- Move: `src/hotswap.rs` → `src/model/hotswap.rs`; `src/interrogate.rs` → `src/model/interrogate.rs`; shims at old paths
- Replace: `src/control_api.rs` with the shim (`pub use crate::proxy::{ControlApi, ProfileMeta, HANDLER_PATHS, serve, EnsureRequest, …}` — every item a test or `main.rs` names)
- Move tests: unit tests (`parse_*`, `estimate_footprint_*`, `stage_from_outcome_*`) into `model/oracle.rs` / `proxy/ensure.rs`; the `rig`-based HTTP tests and their helpers into `src/proxy/tests.rs` declared as `#[cfg(test)] mod tests;` in `proxy/mod.rs`

**Interfaces:**
- Consumes: `crate::config::*` (Task 2).
- Produces: `crate::proxy::{ControlApi, ProfileMeta, router, serve, HANDLER_PATHS}`, `crate::proxy::auth::*`, `crate::proxy::streaming::*`, `crate::model::{oracle, hotswap, interrogate}`, `crate::telemetry::{system, nvidia_smi}` — same signatures as today.

- [ ] **Step 1: Move** auth/streaming/hotswap/interrogate (whole-file moves + shims). Verify: Standard Verification.
- [ ] **Step 2: Split `control_api.rs`** per the Files list. Verify: Standard Verification; behavior-diff passes; every new file < 400 lines before `#[cfg(test)]`.
- [ ] **Step 3: Shrink the ratchet** — drop `src/control_api.rs:1`.
- [ ] **Step 4: Commit** — `T2.3: extract proxy/{routes,auth,streaming,openai,health,ensure,envelope} and model/oracle`, `Refs: REQ-ARCH-003, REQ-ARCH-007`.

---

### Task 4: Extract telemetry with async discipline (T2.4)

**Files:**
- Move: `src/gpu.rs` → `src/telemetry/gpu.rs`; shim
- Modify: `src/telemetry/nvidia_smi.rs` — add `pub(crate) async fn probe_device(bin: &str) -> GpuProbe` and `pub(crate) async fn read_sample(bin: &str) -> Result<GpuSample, String>`, both on `tokio::process::Command`; `pub(crate) const NVIDIA_SMI: &str = "nvidia-smi";`
- Create: `src/telemetry/hw_poller.rs` — `pub fn spawn_hw_poller(tx: mpsc::Sender<Event>, has_nvidia: bool)` (Task B body from `main.rs`, unchanged except the two `std::process::Command` calls become `read_sample(NVIDIA_SMI).await`)
- Create: `src/telemetry/port_audit.rs` — `pub fn port_status(port: u16, ss_stdout: Option<&str>) -> String` (the string logic of Task E, `None` = command failed) and `pub fn spawn_port_audit(tx: mpsc::Sender<Event>, port: u16)` running `ss` directly: `Command::new("ss").args(["-lptn", &format!("sport = :{port}")])`
- Modify: `src/telemetry/system.rs` — `pub struct HostInfo { pub cpu_name: String, pub cpu_cores: usize, pub ram_total_gb: f64 }`, `pub fn host_info(sys: &System) -> HostInfo` (the pre-flight scan in `main.rs`)
- Modify: `src/main.rs` — call the above instead of the inline code
- Test: `src/telemetry/port_audit.rs`, `src/telemetry/nvidia_smi.rs` (new `#[cfg(test)]` tests)

`GpuProbe` is `enum GpuProbe { Found { name: String, vram_total_mb: f64 }, NotInstalled, Failed(String) }`; `main.rs` maps it to `gpu_name` / `vram_total` / `has_nvidia` / `gpu_probe_note` exactly as today.

- [ ] **Step 1: Write failing tests** (`/// Verifies: REQ-ARCH-006/AC2` on the port tests, `REQ-ARCH-006/AC1` on the probe test):

```rust
#[test] fn port_status_empty_output_is_offline() {
    assert_eq!(port_status(8080, Some("")), "Port 8080: OFFLINE (Daemon Down)");
}
#[test] fn port_status_llama_server_is_secure() {
    let ss = "LISTEN 0 512 127.0.0.1:8080 0.0.0.0:* users:((\"llama-server\",pid=9,fd=3))";
    assert_eq!(port_status(8080, Some(ss)), "Port 8080: SECURE (llama-server bound)");
}
#[test] fn port_status_other_process_is_blocked_by_name() {
    let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:* users:((\"python3\",pid=7,fd=5))";
    assert_eq!(port_status(8080, Some(ss)), "Port 8080: BLOCKED BY [python3]");
}
#[test] fn port_status_holder_without_users_is_unknown() {
    let ss = "LISTEN 0 4096 127.0.0.1:8080 0.0.0.0:*";
    assert_eq!(port_status(8080, Some(ss)), "Port 8080: BLOCKED BY [UNKNOWN (Requires Sudo?)]");
}
#[test] fn port_status_failed_command_is_audit_error() {
    assert_eq!(port_status(8080, None), "Port 8080: AUDIT ERROR");
}
#[tokio::test] async fn probe_missing_binary_is_not_installed() {
    assert!(matches!(probe_device("saltnitor-no-such-binary").await, GpuProbe::NotInstalled));
}
```

Before writing the expected strings, confirm each one against `v0.2.0:src/main.rs` (Task E and the pre-flight probe). If the code says otherwise, the code wins and the test copies it.

- [ ] **Step 2: Run** `cargo test --lib port_status probe_missing` → FAIL (items missing).
- [ ] **Step 3: Implement** the Files list; delete the inline code from `main.rs`.
- [ ] **Step 4: Verify** — tests pass; `grep -rn "std::process::Command" src/telemetry` → nothing; `grep -rn '"sh"' src/telemetry src/main.rs | grep -v check_dependencies` → nothing; Standard Verification; behavior-diff passes.
- [ ] **Step 5: Commit** — `T2.4: extract telemetry (gpu, nvidia_smi, hw_poller, port_audit) on tokio::process`, `Refs: REQ-ARCH-003, REQ-ARCH-006, REQ-ARCH-007`.

---

### Task 5: Extract service control, journal, preflight, tuner apply (T2.5)

**Files:**
- Move: `src/systemctl.rs` → `src/service/systemd.rs`; shim
- Create: `src/service/journal.rs` — `pub fn spawn_journal_follower(tx: mpsc::Sender<Event>, service: String)` (Task C body)
- Create: `src/service/preflight.rs` — `pub fn check_dependencies() -> Result<(), String>` (same message text) built on `pub(crate) fn find_in_path(cmd: &str, path: Option<&std::ffi::OsStr>) -> bool` (a regular file with any execute bit in some `PATH` entry; empty entries skipped; `None` → false)
- Create: `src/service/tuner_apply.rs` — `upsert_ini_section` (moved with its six `upsert_*` tests, bodies unchanged) and `pub async fn apply(router_ini: PathBuf, section: String, kv: Vec<(String, String)>, service: String, tx: mpsc::Sender<Event>)` (the body of the tuner `Enter` spawn, verbatim)
- Modify: `src/main.rs` — call these

- [ ] **Step 1: Write failing tests** in `preflight.rs` (`/// Verifies: REQ-ARCH-006/AC2`):

```rust
#[test] fn find_in_path_finds_an_executable() { /* tempdir with chmod 755 file "tool" */ assert!(find_in_path("tool", Some(dir.as_os_str()))); }
#[test] fn find_in_path_ignores_a_non_executable_file() { /* chmod 644 */ assert!(!find_in_path("tool", Some(dir.as_os_str()))); }
#[test] fn find_in_path_skips_empty_entries() { /* PATH = ":<dir>" */ assert!(find_in_path("tool", Some(joined.as_os_str()))); }
#[test] fn find_in_path_without_path_is_false() { assert!(!find_in_path("sh", None)); }
```

- [ ] **Step 2: Run** `cargo test --lib find_in_path` → FAIL.
- [ ] **Step 3: Implement** the Files list; `check_dependencies` reads `std::env::var_os("PATH")`.
- [ ] **Step 4: Verify** — `grep -nE 'Command::new\("(systemctl|journalctl|sudo|sh)"\)' src/main.rs` → nothing; Standard Verification; behavior-diff passes (the `upsert_*` tests moved, bodies equal).
- [ ] **Step 5: Commit** — `T2.5: extract service/{systemd,journal,preflight,tuner_apply}; preflight without sh -c`, `Refs: REQ-ARCH-003, REQ-ARCH-006, REQ-ARCH-007`.

---

### Task 6: Extract process control (T2.6)

**Files:**
- Split `src/process.rs` into `src/process/`:
  - `mod.rs` — `pub use` of every public item below (so `saltnitor::process::{Outcome, Target, terminate, ProcessInfo, …}` keeps working)
  - `table.rs` — `ProcessInfo`, `GpuApp`, `parse_compute_apps`, `table`, `snapshot_from_sysinfo`
  - `identity.rs` — `Identity`, `identity`, `tgid`, `classify_pidfd_errno`, `open_pidfd`
  - `target.rs` — `Target`, `Guard`, `check`
  - `signal.rs` — `send`, `terminate_guarded`, `kill_guarded`, `terminate`, `kill`, `describe_terminate`, `describe_kill`
  - `runtime_tree.rs` — `runtime_tree`
  - `error.rs` — `ProcessError`, `Outcome`
- Move inline tests with their functions.

- [ ] **Step 1: Move** per the list. `git mv src/process.rs src/process/mod.rs` first so history follows, then split out of `mod.rs`.
- [ ] **Step 2: Verify** — Standard Verification (includes `tests/process_control.rs`, `tests/process_selection.rs`, acceptance `g1_process`); behavior-diff passes; drop `src/process.rs:1` from the ratchet.
- [ ] **Step 3: Commit** — `T2.6: split process control into process/{table,identity,target,signal,runtime_tree,error}`, `Refs: REQ-ARCH-003, REQ-ARCH-007`.

---

### Task 7a: TUI state and panels (T2.7, part 1)

**Files:**
- Move: `src/app.rs` → `src/tui/state.rs` (`App`, `ProcPane`, `refind`); shim `src/app.rs`. `App`'s public fields, methods and `App::new` signature do not change.
- Create from `src/ui.rs` `draw` (951 lines):
  - `src/tui/mod.rs`: `pub fn draw(f: &mut Frame, app: &mut App)` — size guard, master layout, then calls in today's order; ≤ 100 lines
  - `src/tui/widgets/{mod,popup,footer}.rs`: `centered_rect_absolute`; the hotkeys line
  - `src/tui/modes/inspectors/panel.rs`: GPU and CPU inspector panes, `process_row`, `process_bottom_line`
  - `src/tui/modes/dashboard/panel.rs`: default telemetry deck and the log pane (incl. port title, error title, search title)
  - `src/tui/modes/console/panel.rs`: interrogator deck (`bottom_tab_mode == 0`)
  - `src/tui/modes/hotswap/panel.rs`: hot-swap deck
  - `src/tui/modes/tuner/panel.rs`: tuner popup and `estimate_vram`
  - `src/tui/modes/help/panel.rs`: help overlay
  - each `modes/<m>/mod.rs`: `pub mod panel;` (and later `pub mod keys;`)
- Keep `src/ui.rs`: its `#[cfg(test)] mod tests { … }` block stays **in this file, byte-for-byte**. Above it, only `//! Snapshot tests for the TUI. The module path crate::ui::tests pins the .snap file names (insta names files <module>__<name>.snap); rendering lives in crate::tui.` and private `use` lines that bring every name the tests reach through `super::*` (`draw`, `App`, `ProcPane`, `process_row`, `process_bottom_line`, `ProcessInfo`, ratatui types…). `pub mod ui;` stays in `lib.rs`.

> Why not `insta::with_settings!`: wrapping a snapshot assertion changes the test body, which REQ-ARCH-007 and the T2.0 diff forbid. Keeping the module path is the only route that leaves both the bodies and the `.snap` files untouched (design §3, amended).

**Interfaces:**
- Produces: `crate::tui::draw(f, app)`; per-mode `crate::tui::modes::<m>::panel::render(f: &mut Frame, area: Rect, app: &mut App)` (inspectors: `render_gpu`, `render_cpu`; dashboard: `render_telemetry`, `render_logs`); `crate::tui::state::{App, ProcPane}`.

- [ ] **Step 1: Move `app.rs`** → `tui/state.rs` + shim. Verify: `cargo test --all --locked`.
- [ ] **Step 2: Split `draw`** per the Files list, moving code blocks verbatim. Verify: `cargo test --lib ui::tests` passes with **no** `.snap.new` and `git status --porcelain src/snapshots` empty; Standard Verification; behavior-diff passes.
- [ ] **Step 3: Shrink the ratchet** — drop `src/ui.rs:1`, `src/app.rs:1`.
- [ ] **Step 4: Commit** — `T2.7: TUI state and per-mode panels (snapshots unchanged)`, `Task: T2.7`, `Refs: REQ-ARCH-003, REQ-ARCH-004, REQ-ARCH-007`. Do not tick T2.7 yet.

---

### Task 7b: Keys, actions, dispatch (T2.7, part 2)

**Files:**
- Create: `src/tui/action.rs` —

```rust
pub enum Action {
    Terminate(ProcessInfo),          // x / Delete in an inspector
    ConfirmKill(Target),             // y after X
    ApplyTuner { section: String, kv: Vec<(String, String)> },
    HotSwap(String),                 // Enter on the hot-swap deck
    Interrogate(String),             // Enter on the console input
    Service(ServiceVerb),            // dashboard S / X / R
    KillSwitch,                      // Ctrl+K
    CrashDump,                       // Ctrl+D
}
pub enum ServiceVerb { Start, Stop, Restart }
```

- Create: `src/tui/modes/<m>/keys.rs` for `inspectors`, `tuner`, `console`, `hotswap`, `help`, `search`, `dashboard` — each `pub fn on_key(app: &mut App, key: &KeyEvent) -> Option<Action>`; UI-state changes happen here, side effects become an `Action`. Move `src/proc_keys.rs` into `modes/inspectors/keys.rs` (shim at old path; `tests/proc_keys.rs` unchanged).
- Create: `src/tui/keys.rs` — `pub fn route_key(app: &mut App, key: &KeyEvent) -> Option<Action>`: the precedence chain from `main.rs`'s `Event::Key` arm, delegating to each mode's `on_key`.
- Create: `src/tui/dispatch.rs` — `pub struct DispatchCtx { … }` holding exactly the locals the moved closures capture today (`tx`, router host/port, router bearer, `router_ini`, service name, control port, client bearer, crash-dump dir…), and `pub fn dispatch(action: Action, app: &mut App, ctx: &DispatchCtx)` — the `add_log` line and the `tokio::spawn`/`spawn_blocking` each key did, verbatim, including `start_terminate` and `confirm_kill` from `main.rs`.
- Modify: `src/main.rs` — the key arm becomes `if let Some(a) = tui::keys::route_key(&mut app, &key) { tui::dispatch::dispatch(a, &mut app, &ctx) }`.
- Test: `src/tui/keys.rs` `#[cfg(test)]`

- [ ] **Step 1: Write the characterization tests** against `route_key`, deriving every expectation from `v0.2.0:src/main.rs` (cite the line in a comment). Build `App` with the same constructor values `ui::tests::fixture` uses (copy them, don't import the fixture). At minimum (`/// Verifies: REQ-ARCH-007/AC1`):

```rust
#[test] fn route_key_dashboard_q_quits() { /* 'q' → app.should_quit, None */ }
#[test] fn route_key_dashboard_upper_x_stops_service() { /* 'X' → Some(Action::Service(ServiceVerb::Stop)) */ }
#[test] fn route_key_inspector_upper_x_arms_kill_not_service_stop() { /* show_gpu_inspector, processes set, 'X' → confirm_line set, pending_kill set, None */ }
#[test] fn route_key_pending_kill_y_confirms() { /* → Some(Action::ConfirmKill(_)) */ }
#[test] fn route_key_pending_kill_other_key_cancels() { /* → pending_kill None, None */ }
#[test] fn route_key_inspector_x_terminates_selected() { /* → Some(Action::Terminate(p)) with p.pid == selected */ }
#[test] fn route_key_help_q_closes_help_without_quitting() { }
#[test] fn route_key_tuner_tab_cycles_pages_and_resets_selection() { /* page (p+1)%3, selected 0 */ }
#[test] fn route_key_tuner_enter_applies() { /* → Some(Action::ApplyTuner{..}) with today's section/kv */ }
#[test] fn route_key_console_enter_sends_payload_and_records_history() { /* history push, cap 10, Some(Action::Interrogate(input)) */ }
#[test] fn route_key_hotswap_enter_hot_swaps_selected_model() { }
#[test] fn route_key_search_typing_and_backspace_edit_query() { }
#[test] fn route_key_ctrl_k_is_kill_switch_and_ctrl_d_is_crash_dump() { }
```

- [ ] **Step 2: Run** `cargo test --lib route_key` → FAIL (module missing).
- [ ] **Step 3: Implement** `action.rs`, the seven `keys.rs`, `keys.rs`, `dispatch.rs`; replace the key arm in `main.rs`.
- [ ] **Step 4: Verify** — `route_key_*` pass; `scripts/check-invariants.sh` clean (`tui-boundary` holds: only `dispatch.rs` spawns); Standard Verification; behavior-diff passes.
- [ ] **Step 5: Commit** — `T2.7: per-mode key handlers return Actions; one dispatcher`, `Task: T2.7`, `Refs: REQ-ARCH-003, REQ-ARCH-004, REQ-ARCH-007`; tick T2.7, PROGRESS line.

---

### Task 8: Thin `main.rs`, start-up, function-size limit (T2.8)

**Files:**
- Create: `src/startup.rs` — `pub async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>>`: config load and effective settings, preflight, host/GPU probe, `App::new`, `Event` channel, spawning the key poller (`crate::tui::input::spawn_key_poller(tx)`), hw poller, journal follower, models poller (`crate::model::discovery::spawn_models_poller(tx, host, port)`), port audit, control API; then `crate::tui::run(app, rx, ctx).await`. Every function ≤ 100 lines.
- Create: `src/cli.rs` — `#[derive(Parser)] pub struct Cli` (moved from `main.rs`, unchanged flags)
- Create: `src/tui/input.rs` (key poller), `src/model/discovery.rs` (models poller), `src/tui/run.rs` or inside `tui/mod.rs` — `pub async fn run(app: App, rx: mpsc::Receiver<Event>, ctx: DispatchCtx) -> io::Result<()>`: terminal setup/teardown and the render-and-event loop (non-key `Event` arms move here or into a `tui/events.rs` `apply_event(app, ev)`)
- Modify: `src/main.rs` → `#[tokio::main] async fn main() { … Cli::parse(); startup::run(cli).await … }`, ≤ 150 lines
- Modify: `src/tui/state.rs` — shrink `App::new`'s body under 100 lines (group field initialisers into private helper fns); signature unchanged
- Modify: `Cargo.toml` `[workspace.lints.clippy]` — `too_many_lines = "deny"`
- Modify: `scripts/invariants-baseline.txt` — must hold no `file-size` lines
- Modify: `.github/workflows/ci.yml` `acceptance` job — undo T2.0's temporary split: drop `-- --skip g2_` from the first run line and delete the separate `g2_` step with `continue-on-error: true`, so the G2 structural tests block CI again (T2.0 note; same pattern as CR-9 at G1). Use the Edit tool for this file.

- [ ] **Step 1: Run the red check** — `cargo clippy --lib --bins --locked -- -D clippy::too_many_lines` → 2–3 errors (`main`, `App::new`, plus anything Task 7 left).
- [ ] **Step 2: Move** per the Files list. Keep every exit path's terminal restore (Review Focus 5).
- [ ] **Step 3: Verify** — `cargo test --test acceptance --locked` (all of G1 and G2) passes; `wc -l < src/main.rs` ≤ 150; the clippy command → clean; `grep -c 'file-size' scripts/invariants-baseline.txt` → 0; Standard Verification; behavior-diff passes; `scripts/gate.sh G2` rows 2 and 3 → PASS.
- [ ] **Step 4: Commit** — `T2.8: thin main.rs, startup module, too_many_lines denied at 100`, `Refs: REQ-ARCH-001, REQ-ARCH-004`.

---

### Task 9: Structured internal errors (T2.9)

**Files:**
- Modify: `Cargo.toml` — `thiserror = "2"` (the 2.x already in `Cargo.lock`); the commit body justifies it (REQ-ARCH-008: maintained, MIT/Apache-2.0, already a transitive dependency).
- Modify: `src/config/validation.rs` (`ConfigError`), `src/process/error.rs` (`ProcessError`), `src/error.rs` (`ApiError`) — derive `thiserror::Error` with `#[error("…")]` strings that reproduce today's `Display` output exactly; delete the hand-written `impl Display`/`impl Error`.
- Create: per-module error enums where a module returns `Result<_, String>` internally and no test inspects the `String`: `telemetry::TelemetryError`, `service::ServiceError`, `model::ModelError` (variants = the distinct failure cases in that module). A public fn whose `String` error a test reads keeps its signature; list it in `evidence/G2.md`.
- Modify: every remaining `let _ =` in `src/` (38 today: `main.rs` 22 — now spread out —, `control_api` 9, `interrogate` 6, `systemctl` 1) — either handle the result or add `// ignored: <reason>` on the same or previous line.
- Create: `docs/specs/vnext/evidence/G2.md` — a section "Ignored results (T2.9)" listing `file:line — reason` for each, and "String errors kept (T2.9)".

- [ ] **Step 1: Write a failing test** in `src/error.rs` tests (new) that formats one `ApiError`, one `ConfigError`, one `ProcessError` and asserts today's exact strings (copy them from current `Display` impls). `/// Verifies: REQ-ERR-005/AC1`.
- [ ] **Step 2: Convert** the three types; the test still passes (proves equal output). Then the new enums.
- [ ] **Step 3: Annotate** every `let _ =`; verify with `grep -rn 'let _ =' src | grep -v 'ignored:'` → only lines whose previous line carries the comment (check by eye; list in G2.md).
- [ ] **Step 4: Verify** — Standard Verification (incl. `cargo deny check` in CI); behavior-diff passes.
- [ ] **Step 5: Commit** — `T2.9: thiserror errors per module; every ignored result justified`, `Refs: REQ-ERR-004, REQ-ERR-005, REQ-ARCH-008`.

---

### Task 10: CONTRIBUTING architecture (T2.10)

**Files:**
- Modify: `CONTRIBUTING.md` — a "Where things live" section: the module map (the tree from design §4 as it actually ended up), the one-key-press flow diagram, the three CI guards and how to fix each, the shim rule, the SV commands (CLAUDE.md §3).
- Modify: `CLAUDE.md` §4 — replace the "How the code works today (`c89f278`)" diagram and bullets with the P2 layout (stay ≤ 220 lines, REQ-DOC-005).

- [ ] **Step 1: Write** both; every path named must exist (`for p in $(grep -oE 'src/[a-z_/]+\.rs' CONTRIBUTING.md); do test -e $p || echo MISSING $p; done` → prints nothing).
- [ ] **Step 2: Verify** — `wc -l < CLAUDE.md` ≤ 220; spec_lint OK.
- [ ] **Step 3: Commit** — `T2.10: CONTRIBUTING module map and SV commands`, `Refs: REQ-DOC-003`.

---

### Gate G2 (controller + operator, after Task 10)

- `scripts/gate.sh G2` → automated rows PASS.
- Row 4 (async discipline): inspection notes in `evidence/G2.md`.
- D1 `[HUMAN]`: operator runs the TUI against `fake-llama-server` with a temp `router_ini` — hot-swap, tuner apply, interrogator stream behave as at G1.
- V: fresh verifier (Sonnet), not an implementer, re-runs the G1 falsification set against the P2 head; report in `evidence/G2-verifier.md`.
- Verdict written by the operator only.
