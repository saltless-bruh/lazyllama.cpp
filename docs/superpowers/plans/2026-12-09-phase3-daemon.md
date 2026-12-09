# Phase 3 — Daemon / TUI / CLI Split Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** split `saltnitor` into a headless daemon that owns the proxy, state and the `llama-server` runtime, and two clients (TUI, CLI) that can come and go without disturbing inference.

**Architecture:** the daemon reuses today's producers and `ControlApi` unchanged behind a fan-in hub (`mpsc<Event>` → daemon state + `broadcast<WireEvent>`); one axum `Router` is served on the existing loopback TCP listener and on a peer-checked Unix socket. Managed mode starts `saltnitor runtime-guard`, which owns the `llama-server` process group and kills it when the daemon dies. The TUI keeps `App`, panels and snapshots, and gets its `Event`s from the daemon's SSE stream through `tui/bridge.rs`.

**Tech Stack:** Rust 2024, tokio, axum 0.8 (`Listener` for `UnixListener`), reqwest 0.13 (`unix_socket`), rustix (`process`, `fs`), clap, ratatui + insta, `fake-llama-server`. New: `tracing`, `tracing-subscriber` (T3.11), `assert_cmd` (dev, named by T3.1).

**Spec:** `docs/superpowers/specs/2026-12-03-phase3-daemon-design.md` (APPROVED 2026-12-09) → `docs/specs/vnext/tasks.md` Phase 3 → `docs/specs/vnext/requirements.md`. Spec wins on conflict.

## Global Constraints

- **Entry gate:** Task 0 (T3.0, independent author, branch `p3/acceptance`) is merged into `vnext` and operator-approved before Task 1. Never edit what T3.0 wrote; a defect in it is a CR or a question to the operator.
- **Push rule:** do not push the T3.0 merge alone (its harness change turns G1 red until Task 1 adds `daemon`). Push T3.0 + Task 1 together.
- **One task = one T3.x**, in numeric order (CLAUDE.md §2). Commit trailer: `Task: T3.n`, `Refs: REQ-…`. Tick `tasks.md`, append `PROGRESS.md` in the same commit.
- **SV after every task:** `cargo fmt --all --check`; `cargo clippy --all-targets --all-features --locked -- -D warnings`; `cargo test --all --locked`; `python3 docs/specs/vnext/tools/spec_lint.py`; `cargo test --test acceptance --locked -- --skip g3_`.
- **Structure (P2 rules):** ≤ 400 lines per file before `#[cfg(test)]`; ≤ 100 lines per fn; `main.rs` ≤ 150; no `utils`/`helpers` names; only `src/tui/dispatch.rs` causes side effects from the TUI.
- **§6 values, no literals in `src/` (INV-04):** add to `src/config/schema.rs` beside `DEFAULT_MAX_BODY_BYTES`, each with a `/// §6` doc line: `SHUTDOWN_GRACE_MS: u64 = 30_000`, `HEALTH_PROBE_MS: u64 = 2_000`, `MODEL_LOAD_MS: u64 = 300_000`, `STARTUP_MS: u64 = 2_000`, `TUI_INPUT_LATENCY_MS: u64 = 100`. `process.term_grace_ms` stays the config value. Not config keys in P3.
- **Paths:** `RuntimePaths { dir, socket, token, lock }` = `$XDG_RUNTIME_DIR/saltnitor/{saltnitor.sock, admin.token, daemon.lock}`. Daemon refuses to start when `XDG_RUNTIME_DIR` is unset.
- **Signals:** exact PIDs / process groups the daemon created only (INV-09). Loopback only (INV-06/07). No `unwrap`/`expect` on I/O, parse, subprocess or channel results outside tests (REQ-ERR-004/AC1).
- **Tests:** `fake-llama-server` only; never the live router, units, GPU or real `XDG_RUNTIME_DIR`. Every AC test carries `/// Verifies: REQ-…/ACn`. New snapshots (OFFLINE, F6, F7) are `[HUMAN]`-approved: stop and show them.
- **Live system read-only:** never touch `~/ai-models/llama.cpp/`, `llama-router.service`, `/etc/sudoers.d/saltnitor`, `~/.config/saltnitor/config.toml`, `~/ai-runtimes/*`.

## Review Focus

1. **Socket path too long** (`XDG_RUNTIME_DIR` deep enough that `…/saltnitor/saltnitor.sock` > 107 bytes): the daemon exits 1 naming the path and the limit; no panic. → Task 3 test `long_runtime_dir_is_refused_with_a_clear_error`.
2. **Restart after a crash** (daemon SIGKILLed: stale socket file and lock file left): the next `saltnitor daemon` starts normally. → Task 8 test `restart_after_sigkill_reuses_stale_socket_and_lock`.
3. **Daemon restarted under an attached TUI**: the TUI shows OFFLINE, then reconnects by itself, re-reading the new admin token. → Task 6 test `bridge_reconnects_after_daemon_restart`.
4. **Runtime dies on its own** (crash or OOM at start): status shows `CRASHED`/`OOM_RECOVERY` path with the reason; at most one automatic retry, no restart storm. → Task 5 test `runtime_exit_moves_state_to_crashed_without_restart_loop`.
5. **Old admin token after restart**: a token from the previous start is rejected (401); the file is 0600 and replaced atomically. → Task 3 test `previous_start_token_is_rejected`.

---

### Task 0: T3.0 — G3 acceptance tests (independent author) `[HUMAN]`

**Files:** brief `docs/superpowers/briefs/g3-daemon-brief.md` (written). Author output per the brief.

- [ ] **Step 1:** Commit the brief and this plan on `vnext` (`Refs: REQ-TST-012, REQ-TST-014`).
- [ ] **Step 2:** Dispatch the independent author (Sonnet subagent, `isolation: "worktree"`, branch `p3/acceptance`) with only: "Read and follow `docs/superpowers/briefs/g3-daemon-brief.md`." Do not pass this plan or the design.
- [ ] **Step 3:** Run on `p3/acceptance`: `cargo test --test acceptance --locked g3_ 2>&1 | tail -40`. Expected: every `g3_` test fails because `daemon` is an unknown subcommand (clap exit 2), nothing else.
- [ ] **Step 4:** STOP. Show the operator the branch diff, the red run and the README section. On approval: `git merge --no-ff p3/acceptance`, tick T3.0, PROGRESS line `T3.0: operator approval`. Do not push yet (Global Constraints).

### Task 1: T3.1 — CLI skeleton and `config check`

**Files:**
- Create: `src/cli/{mod,args,output,config_check}.rs` (replaces `src/cli.rs`); `tests/cli_skeleton.rs`
- Modify: `src/main.rs`, `src/lib.rs`, `src/config/schema.rs` (§6 consts; `#[derive(Serialize)]` on `ConfigV1` and children), `Cargo.toml` (dev: `assert_cmd`)

**Interfaces:**
- Produces: `cli::args::{Cli, Command}` — `Cli { #[command(subcommand)] command: Option<Command>, #[arg(long, global)] json: bool, #[arg(long, global)] config: Option<PathBuf>, port, host, service_name (as today, global) }`; `Command::{Daemon { allow_root: bool }, Tui, Status, Config(ConfigCmd::Check), Model(..), Profile(..), Service(..), Process(..), Runtime(..), Bench(..), Trace(..), Tune(..), RuntimeGuard(GuardArgs) /* #[command(hide)] */}`.
- Produces: `cli::output::Exit` — `#[repr(i32)] enum Exit { Ok=0, Error=1, Usage=2, Offline=3, Unauthorized=4, Rejected=5, VerifyFailed=6 }`; `fn color_enabled(is_tty: bool, no_color: Option<&OsStr>) -> bool`.
- Produces: `cli::run(cli: Cli) -> Exit` (async); `main.rs` maps it to `std::process::exit`.

- [ ] **Step 1: Write failing tests** in `tests/cli_skeleton.rs` with `assert_cmd::Command::cargo_bin("saltnitor")`:
  - `config_check_valid_exits_0_and_redacts_secrets` — config with `control_token = "s3cret-tok"` → exit 0, stdout contains `control_token` and `***`, never `s3cret-tok`. `/// Verifies: REQ-CFG-013/AC1`
  - `config_check_invalid_exits_2_with_diagnostic` — `port = "x"` → exit 2, stderr has `file:line:col`. `/// Verifies: REQ-CFG-013/AC1, REQ-CLI-003/AC1`
  - `unbuilt_command_exits_1_not_available` — `saltnitor bench run` → exit 1, stderr `not available in this version`. `/// Verifies: REQ-CLI-001/AC2`
  - `json_flag_prints_json_only` — `saltnitor --json config check` → stdout parses as one JSON object. `/// Verifies: REQ-CLI-002/AC1`
  - unit test `color_enabled` table: (tty, None)→true; (tty, Some(""))→false; (not tty, None)→false. `/// Verifies: REQ-CLI-005/AC1`
- [ ] **Step 2:** `cargo test --test cli_skeleton` → FAIL (unknown subcommand / no `cli::output`).
- [ ] **Step 3:** Implement. `config check` uses `config::load` + `resolve_control_token`, never starts a listener; redacts `control_token`, `infer_bearer` as `"***"`. Transitional ruling: `Daemon` and `Tui` both call today's `startup::run` until Tasks 2 and 6 replace them (keeps G1 green: the harness now launches `daemon` in a pty). `Status` → exit 1 "not available in this version" until Task 7. `RuntimeGuard` → exit 1 until Task 5.
- [ ] **Step 4:** `cargo test --test cli_skeleton` → PASS; then SV incl. acceptance `--skip g3_` → G1 green again.
- [ ] **Step 5:** Commit `T3.1: CLI skeleton, config check, exit codes` (`Refs: REQ-CLI-001, REQ-CLI-003, REQ-CLI-004, REQ-CLI-005, REQ-CFG-013`). Push now (T3.0 + T3.1).

### Task 2: T3.2 — Daemon core and state machine

**Files:**
- Create: `src/daemon/{mod,state,server,tasks,wire}.rs`, `tests/daemon_core.rs`
- Modify: `src/events.rs` (+`LoadStarted { profile }`, `LoadFinished { profile, outcome }`)
- Modify: `startup.rs` (split: `startup::settings` keeps `load_settings`/`scan_host`/`preflight`; producers + proxy move to `daemon::run`), producers `spawn_*` return `JoinHandle<()>`, `proxy/routes.rs::serve` → `pub async fn bind(addr) -> io::Result<TcpListener>` + `serve_on(listener, router, shutdown)`, `proxy/ensure.rs` sends `Event::LoadStarted{profile}` / `Event::LoadFinished{profile, outcome: LoadOutcome}` (`LoadOutcome::{Ok, Oom, Failed(String)}`), `StatusOut` built by daemon.

**Interfaces:**
- Produces `daemon::state`: `enum DaemonState { Starting, ModelLoading, Ready, Degraded, OomRecovery, Crashed }` (serde `SCREAMING_SNAKE_CASE`); `enum Input { Started, LoadBegin, LoadOk, LoadOom, LoadRetry, Degrade, Recover, Crash, ManualStart }`; `fn next(s: DaemonState, i: Input) -> Result<DaemonState, Illegal>`.
- Produces `daemon::tasks`: `struct TaskRegistry` (Arc, `snapshot() -> Vec<TaskStatus>`); `TaskStatus { name: String, state: TaskRun /* running|restarting|failed */, restarts: u32, last_error: Option<String> }`; `fn supervise(reg, name: &'static str, restartable: bool, start: impl Fn() -> JoinHandle<()> + Send + 'static)`. Back-off: `BACKOFF_START_MS`/`BACKOFF_MAX_MS` named consts (design §14).
- Produces `daemon::Shared` (Arc): `state: watch::Sender<DaemonState>`, `latest_hw: RwLock<Option<HwSample>>`, `resident: RwLock<Resident>`, `tasks: TaskRegistry`, `events: broadcast::Sender<WireEvent>`, `logs: Mutex<LogRing>`.
- Produces `daemon::wire::WireEvent` (serde, tag `kind`): `Telemetry(HwSample)`, `Log { line }`, `State { from, to }`, `Models { ids }`, `PortAudit { text }`, `ActiveModel { profile }`, `Error { source, message }`, `Task(TaskStatus)`, `Lagged { dropped: u64 }`. `HwSample` mirrors `Event::HardwareUpdate` fields; add `Serialize, Deserialize` to `ProcessInfo`, `GpuSample`, `Metrics`.
- Produces `daemon::run(settings, opts: DaemonOpts) -> Result<(), DaemonError>`; `DaemonOpts { allow_root: bool }`.
- `/v1/status` JSON: `{daemon_state, version, api_version: "1", runtime: {id: "default", mode, commit: null, binary_hash_prefix: null, unknown_reason: "runtime probing arrives in P4", health}, resident: {profile, unit_state, since}, telemetry: {vram_used_mb, vram_total_mb, ram_used_gb, ram_total_gb, gpu_util_pct}, startup_residency, tasks}`; unknown values `null` (INV-18); no P4+ sections.

- [ ] **Step 1: Write failing tests.**
  - `state.rs` unit: `every_appendix_e_edge_is_allowed` (table of 11 legal `(from, input, to)`, incl. `Crash` from all 6 states) and `every_other_pair_is_illegal` (exhaustive loop over `DaemonState × Input` minus the table). `/// Verifies: REQ-DMN-007/AC1`
  - `tasks.rs` unit: `failed_restartable_task_is_reported_and_restarted` (start closure panics on 1st call; within 2 s snapshot shows `restarts == 1`, `last_error` contains the panic text, log line emitted) and `non_restartable_failure_degrades` (state → `Degraded`). `/// Verifies: REQ-ERR-004/AC2`
  - `tests/daemon_core.rs`: `setsid_daemon_without_tty_serves_healthz` (spawn `setsid saltnitor daemon </dev/null`, temp `HOME` + `XDG_RUNTIME_DIR`, external mode) `/// Verifies: REQ-DMN-001/AC1`; `status_is_built_from_daemon_state` (keys above present; `daemon_state == "READY"`; no `oracle`/`requests`/`lab`/`remote` keys) `/// Verifies: REQ-PRX-015/AC1, REQ-PRX-015/AC2`; `occupied_control_port_exits_non_zero` `/// Verifies: REQ-ERR-005/AC2`.
- [ ] **Step 2:** run them → FAIL.
- [ ] **Step 3:** Implement. `daemon::run`: refuse UID 0 without `allow_root` (exit 1 message); require `XDG_RUNTIME_DIR`; `Starting`; bind TCP (fail → `Err`, `main` exits 1); spawn hub task (consumes `mpsc<Event>`: update `Shared`, map to `WireEvent`, `broadcast.send`; `LoadStarted/Finished` drive `next`), supervised producers (hw, models, port audit restartable; proxy not); `Started` → `Ready`. Log to stdout via `println!` for now (Task 11 converts). `Command::Daemon` now calls `daemon::run`; `Command::Tui` still `startup::run`.
- [ ] **Step 4:** tests PASS; SV; acceptance `g1_` green (harness uses `daemon`; G1 checks only HTTP).
- [ ] **Step 5:** Commit `T3.2: headless daemon core, state machine, supervised tasks, /v1/status from daemon state`.

### Task 3: T3.3 — Local admin transport

**Files:** Create `src/daemon/{admin,paths,token}.rs`, `tests/admin_transport.rs`. Modify `src/proxy/auth.rs` (POLICY rows, `Presented.admin_valid`, admin token grants inference scope), `src/proxy/routes.rs` (`HANDLER_PATHS` + `router(api, auth, admin: AdminRoutes)`), `Cargo.toml` (`rustix` features `+fs`).

**Interfaces:**
- `daemon::paths::RuntimePaths::from_env(get: &dyn Fn(&str) -> Option<String>) -> Result<RuntimePaths, PathsError>`; `PathsError::{Unset, TooLong { path, max: 107 }}`; `fn ensure_dir(&self) -> io::Result<()>` (creates 0700, fixes mode if it exists and is ours).
- `daemon::token::AdminToken::generate_and_write(path) -> io::Result<AdminToken>` (32 random bytes hex from `/dev/urandom`; write to `admin.token.tmp` 0600, `rename`); `AdminToken::matches(&self, presented: &str) -> bool` (constant-time via `auth::token_matches`).
- `daemon::admin::peer_allowed(peer_uid: u32, daemon_uid: u32) -> bool`; `struct PeerCheckedUds(UnixListener)` implementing `axum::serve::Listener` whose `accept` drops connections whose `peer_cred().uid()` ≠ daemon UID before reading a byte; connect-info `Via::{Uds, Tcp(SocketAddr)}`.
- Admin routes (all `Scope::Admin`, `Auth::Required`): `GET /admin/session`, `GET /admin/events`, `GET /admin/processes`, `POST /admin/processes/{pid}/term`, `POST /admin/processes/{pid}/kill`, `POST /admin/runtime/start|stop|restart|emergency-stop`, `POST /admin/tuner/apply`, `POST /admin/hotswap`, `POST /admin/crash-dump`, `GET /admin/profiles`. Handlers not yet built return `ENDPOINT_NOT_SUPPORTED` until their task. `/admin/session` → `SessionInfo { host: HostFacts, settings: ClientSettings, recent_logs: Vec<String> }` (ruling: needed to build `App` client-side; design §6.1 lists `/admin/*` as open-ended per Appendix A).
- `decide()`: `Scope::Admin` ⇒ `Ok` only if `admin_valid` (UDS peer or admin bearer), even when no `control_token` is configured. `bearer_valid` for inference = control token **or** admin token.

- [ ] **Step 1: Write failing tests.** Unit: `peer_allowed` (same → true, other → false) `/// Verifies: REQ-SEC-008/AC2`; `decide_admin_*` table (UDS → ok; admin bearer → ok; inference bearer → `AuthForbidden`; none with no control_token → `AuthRequired`) `/// Verifies: REQ-SEC-007/AC1`; `router(.., AdminRoutes::Off)` → `/admin/session` 404 `/// Verifies: REQ-SEC-007/AC2`; `long_runtime_dir_is_refused_with_a_clear_error`; `tests/admin_transport.rs`: `runtime_dir_0700_socket_0600` `/// Verifies: REQ-SEC-008/AC1`; `uds_session_works_without_token` `/// Verifies: REQ-DMN-003/AC1`; `loopback_admin_needs_admin_token` and `inference_key_rejected_on_admin` `/// Verifies: REQ-SEC-007/AC1`; `previous_start_token_is_rejected`; `root_refused_without_allow_root` — unit test of `fn root_refusal(euid: u32, allow_root: bool) -> Option<&'static str>` `/// Verifies: REQ-SEC-010/AC2`. `tests/auth_policy.rs` stays green (POLICY = HANDLER_PATHS).
- [ ] **Step 2:** FAIL. **Step 3:** implement; `daemon::run` binds UDS after TCP (unlink a stale socket first only if `connect` to it fails), writes token, serves the same `Router` on both. **Step 4:** PASS + SV. **Step 5:** Commit `T3.3: admin API on UDS (peer-UID) and loopback (admin token)`.

### Task 4: T3.4 — Event stream

**Files:** Create `src/daemon/events.rs`; Modify `src/daemon/admin.rs`; Test inline + `tests/admin_events.rs`.

**Interfaces:** `pub const EVENT_CAPACITY: usize` (comment: why the size); `fn sse_stream(rx: broadcast::Receiver<WireEvent>) -> impl Stream<Item = Result<SseEvent, Infallible>>` — SSE `event:` = `kind`, `data:` = JSON; `RecvError::Lagged(n)` → `event: lagged`, `data: {"dropped":n}`, continue; `Closed` → end.

- [ ] **Step 1:** Tests: unit `lagged_receiver_yields_lagged_then_continues` (send `EVENT_CAPACITY + 10` before polling; first item is `lagged` with `dropped == 10`, then events) `/// Verifies: REQ-DMN-004/AC2`; integration `stalled_consumer_does_not_block_daemon` (open `/admin/events` over UDS, never read; flood 10× capacity log events; `/healthz` and `/v1/status` each answer < 1 s; on resuming read, a `lagged` event arrives) `/// Verifies: REQ-DMN-004/AC1, REQ-DMN-004/AC2`.
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS + SV. **Step 5:** Commit `T3.4: /admin/events SSE with lagged notices`.

### Task 5: T3.5 — Managed runtime and external mode

**Files:** Create `src/runtime/{mod,process,guard,health,logs}.rs`, `tests/runtime_managed.rs`. Modify `src/config/schema.rs` (+`runtime_process_mode: Option<ProcessMode>`, `llama_server: Option<String>`), `src/config/validation.rs`, `src/service/{systemd,preflight}.rs`, `src/cli/args.rs` (`RuntimeGuard`), `tools/fake-llama-server` only if T3.0 did not already add `fork_worker`.

**Interfaces:**
- `runtime::Mode::{Managed { binary: PathBuf }, External { unit: String }}`; `fn effective_mode(cfg: &ConfigV1) -> (Mode, Option<String /* why-log */>)` — `Managed` only when `llama_server` is set; explicit `runtime_process_mode = "managed"` without `llama_server` is `CONFIG_INVALID` (exit 2).
- `runtime::Runtimes` = `HashMap<RuntimeId, RuntimeHandle>` with one `"default"` (design §11).
- `runtime::process::Spawner::start() -> Spawner` — owns the long-lived OS thread `runtime-spawner`; `Spawner::spawn(cmd: GuardCommand) -> Result<GuardChild, SpawnError>`. The thread sets `PR_SET_PDEATHSIG(SIGTERM)` in `pre_exec` via `rustix::process::set_parent_process_death_signal` (`// SAFETY:` async-signal-safe syscall only).
- `GuardCommand { binary, args: Vec<OsString>, term_grace_ms }`; managed args exactly `--models-preset <router_ini> --models-max 1 --host 127.0.0.1 --port <port> --api-key <random>`.
- `runtime::guard::main(args: GuardArgs) -> Exit` (hidden subcommand `runtime-guard --term-grace-ms N -- <bin> <args…>`): `PR_SET_CHILD_SUBREAPER`; spawn router with `process_group(0)`; on SIGTERM: if `getppid()` changed (daemon dead) → `kill(-G, SIGKILL)` at once, else SIGTERM to `-G`, SIGKILL after grace; then SIGKILL every remaining descendant found by walking `/proc/*/stat` ppid links from the guard PID; reap all; exit.
- `runtime::health::probe(port, api_key) -> Health` (`GET /health`, timeout `HEALTH_PROBE_MS`); `wait_healthy(.., MODEL_LOAD_MS)`. `Health::{Healthy, Unhealthy(String), Exited(String)}`.
- `runtime::logs::LogRing::with_capacity(LOG_RING_LINES /* 1_000, REQ-DMN-011 */)`; guard stdout/stderr read line by line → ring + `WireEvent::Log` + crash record on exit.
- `fn port_preflight(port) -> Result<(), PortHeld { pid: Option<u32> }>` → `RUNTIME_START_FAILED` "port N held by pid P".
- `runtime::emergency_stop(rt, vram: &dyn Fn() -> Option<u64>) -> EmergencyReport { vram_before_mb, vram_after_mb, mode }`; external → `systemctl stop` via `service::systemd`.
- Managed upstream key: `ControlApi` uses the random key instead of `infer_bearer` (REQ-SEC-009/AC2).

- [ ] **Step 1:** Tests (`tests/runtime_managed.rs`, fake as `llama_server`, scenario `fork_worker: true`):
  - `daemon_sigkill_leaves_no_runtime_tree_within_2s` and `daemon_sigterm_stops_runtime_tree` — collect router PID, worker PID (from `FAKE_WORKER`), PGID; after kill, poll `/proc` ≤ 2 s: none alive, no process with that PGID. `/// Verifies: REQ-SVC-002/AC1`
  - `runtime_survives_past_blocking_pool_keepalive` — keep runtime up 15 s (> tokio's 10 s keep-alive); still alive. `/// Verifies: REQ-SVC-002/AC1`
  - `runtime_binds_loopback_with_api_key` — fake's recorded argv has `--host 127.0.0.1` and `--api-key`; upstream request carries that key. `/// Verifies: REQ-SEC-009/AC1, REQ-SEC-009/AC2`
  - `runtime_output_lands_in_log_ring` — fake prints lines; `/admin/session.recent_logs` and `/admin/events` show them; ring keeps last 1 000 of 1 200. `/// Verifies: REQ-DMN-011/AC1`
  - `health_timeout_marks_unhealthy` — scenario delays `/health` beyond `HEALTH_PROBE_MS`. `/// Verifies: REQ-RT-016/AC1`
  - `emergency_stop_reports_vram_before_and_after` — fake `nvidia-smi` script on `PATH` returns 3000 then 200 MiB. `/// Verifies: REQ-PROC-008/AC1, REQ-MIG-007/AC5`
  - `busy_runtime_port_fails_start_naming_pid`; `runtime_exit_moves_state_to_crashed_without_restart_loop`.
  - unit: `effective_mode` table (none → External + reason; path → Managed; `"external"` + path → External; `"managed"` without path → error) `/// Verifies: REQ-SVC-001/AC1, REQ-SVC-001/AC2`; external argv `systemctl --user …` vs `sudo -n systemctl …` `/// Verifies: REQ-SVC-003/AC1`; journal follower started once by daemon in external mode `/// Verifies: REQ-DMN-011/AC2`.
- [ ] **Step 2:** FAIL. **Step 3:** implement; wire `POST /admin/runtime/{start,stop,restart,emergency-stop}`; state: runtime exit → `Crash`; OOM at load → `OomRecovery` → one `LoadRetry` → `Ready` or `Crashed`. **Step 4:** PASS + SV; `g3_` orphan test from T3.0 now passes: `cargo test --test acceptance g3_ 2>&1 | tail`. **Step 5:** Commit `T3.5: managed runtime under runtime-guard; external mode via systemd`.

### Task 6: T3.6 — TUI as daemon client

**Files:** Create `src/client/{mod,transport,events}.rs`, `src/daemon/actions.rs` (handlers for `/admin/processes*`, `/admin/tuner/apply`, `/admin/hotswap`, `/admin/crash-dump`: today's `dispatch.rs` bodies moved, behavior unchanged, BD-19 kept), `src/tui/{bridge,offline}.rs`, `src/tui/modes/logs/{keys,panel}.rs`, `src/tui/modes/processes/{keys,panel}.rs` (F6 reuses the inspectors' table widgets). Modify `src/tui/{run,dispatch,keys,mod}.rs`, `src/tui/modes/help/panel.rs` (F-keys listed), `CHANGELOG.md` (F1/F6/F7 bindings, REQ-TUI-005), `src/cli/mod.rs` (`Tui` → `tui::run_client`). Delete: `startup::run` (no all-in-one mode).

**Interfaces:**
- `/admin/session` and `/admin/profiles` are built in Task 3; the four action routes here.
- `client::Client::connect(paths: &RuntimePaths, control_port: u16) -> Result<Client, Offline>`; `Offline { tried: Vec<String> }` (`"unix:<socket>"`, `"http://127.0.0.1:<port>"`); UDS first (`reqwest::ClientBuilder::unix_socket`), then loopback with `admin.token`.
- `Client::{session() -> SessionInfo, status() -> serde_json::Value, get(path), post(path, body) -> Result<Value, ClientError>, events() -> impl Stream<Item = Result<WireEvent, ClientError>>}`; `ClientError::{Offline, Unauthorized, Rejected(String), Http(u16, String), Decode(String)}`.
- `tui::bridge::to_event(w: WireEvent) -> Option<Event>` (inverse of the hub mapping; `State`/`Task`/`Lagged` → `None` or a log line) and `tui::bridge::run(client, tx)` → on stream end sends `Event::Offline`, then reconnects every `RECONNECT_MS` (named const, 1 s).
- `tui::run_client(cfg_path: Option<PathBuf>) -> Exit`: loads config (invalid → exit 2, keeps `g1_config`), connects, builds `App` from `SessionInfo`, runs the existing loop; the only local producer is `tui::input::spawn_key_poller`. `App.offline: Option<Offline>` renders `tui::offline::draw`.
- `dispatch.rs`: each `Action` → one `client` call on a spawned task, result → `Event::LogLine` (`Interrogate` unchanged: it is an inference client).
- F-keys: `F1` → dashboard, `F6` → processes, `F7` → logs.
- `src/events.rs` +`Offline(Offline)` and `Online`.

- [ ] **Step 1:** Tests: `bridge_maps_recorded_sse_to_events` (recorded SSE as an inline string; `tests/fixtures/` is protected) `/// Verifies: REQ-TUI-001/AC1`; `bridge_reconnects_after_daemon_restart`; `offline_screen_lists_endpoints` snapshot `/// Verifies: REQ-TUI-001/AC2, REQ-DMN-007/AC2`; `f6_processes_screen` and `f7_logs_screen` snapshots `/// Verifies: REQ-TUI-003/AC1, REQ-TUI-009/AC1`; `fkeys_switch_screens` `/// Verifies: REQ-TUI-005/AC1`; `n_a_shown_for_missing_gpu_via_bridge` `/// Verifies: REQ-TUI-006/AC1`; `admin_term_signals_exact_pid_with_start_time` (spawn `sleep`; `POST /admin/processes/{pid}/term` with its `start_time` ends it; a wrong `start_time` is refused) `/// Verifies: REQ-ARCH-005/AC1`; `admin_tuner_apply_writes_temp_router_ini` (temp `router_ini`, section updated, restart failure logged); `key_render_latency_under_budget_while_streaming` (TestBackend, 1 000 telemetry events queued, key handled and drawn ≤ `TUI_INPUT_LATENCY_MS`) `/// Verifies: REQ-NFR-003/AC1`; `tui_offline_spawns_nothing` (binary in pty, no daemon: after 3 s no listener on control port, no child processes) `/// Verifies: REQ-TUI-001/AC2, REQ-ARCH-005/AC1`. Existing snapshots: unchanged, `git status --porcelain src/snapshots` empty. `/// Verifies: REQ-MIG-007/AC3, REQ-MIG-007/AC4, REQ-TUI-008/AC1` on the existing size-guard test stays as is.
- [ ] **Step 2:** FAIL. **Step 3:** implement.
- [ ] **Step 4:** PASS + SV; `g3_` "TUI quits mid-stream" passes.
- [ ] **Step 5:** STOP for `[HUMAN]`: show the three new `.snap` files to the operator; on approval commit `T3.6: TUI is a daemon client; OFFLINE, F6, F7` with `Protected-change: new snapshots (OFFLINE, F6, F7), operator-approved`.

### Task 7: T3.7 — CLI commands

**Files:** Create `src/cli/{status,model,profile,service,process}.rs`, `tests/cli_commands.rs`, `docs/cli.md` (command reference + JSON shapes, REQ-CLI-002).

**Interfaces:** each `async fn run(client: Result<Client, Offline>, args, json: bool) -> Exit`. Map: `Offline` → print `OFFLINE` (+ tried endpoints on stderr) → `Exit::Offline`; `Unauthorized` → 4; `Rejected` → 5; usage → 2. `service stop` and `process kill` without `--yes` → exit 2 before connecting (REQ-CLI-004/AC2). Routes: `status` → `GET /v1/status`; `model list` → `GET /v1/models`; `profile list` → `GET /admin/profiles`; `service` → `/admin/runtime/*`; `process list|term|kill` → `/admin/processes…` (term/kill body `{start_time}` from a fresh list).

- [ ] **Step 1:** Tests (daemon + fake runtime): one per command for exit 0 with `--json` parsing; `status_offline_exits_3_prints_offline`; `wrong_admin_token_exits_4` (no socket, bad `admin.token`); `kill_without_yes_exits_2`; `stop_without_yes_exits_2`; `no_color_when_not_tty` (no `\x1b[` in output). `/// Verifies:` REQ-CLI-001/AC1, REQ-CLI-002/AC1, REQ-CLI-003/AC1, REQ-CLI-004/AC1, REQ-CLI-004/AC2, REQ-SVC-005/AC1, REQ-DMN-007/AC2 as applicable.
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS + SV; `g3_` CLI rows pass. **Step 5:** Commit `T3.7: status, model, profile, service, process commands`.

### Task 8: T3.8 — Single instance, shutdown, startup residency

**Files:** Create `src/daemon/{lock,shutdown}.rs`, `tests/daemon_lifecycle.rs`. Modify `src/config/schema.rs` (+`preload_profile: Option<String>`, must name a profile → else `CONFIG_INVALID`).

**Interfaces:** `lock::acquire(path) -> Result<LockGuard, Held { pid: u32 }>` (`rustix::fs::flock` non-blocking exclusive; writes PID). Second daemon: stderr `saltnitor: daemon already running (pid P, socket S)`, exit 1. `shutdown::wait_signal()` (SIGTERM, SIGINT) → axum graceful shutdown; in-flight given `SHUTDOWN_GRACE_MS`, then aborted; then runtime stop (Task 5), remove socket + token, drop lock. Status `startup_residency`: `"preloaded" | "on_first_request" | "preload_failed"` (+ `startup_residency_reason` when failed).

- [ ] **Step 1:** Tests: `second_instance_exits_1_with_pid_and_socket` `/// Verifies: REQ-DMN-008/AC1`; `sigterm_drains_inflight_stream_then_cleans_up` (stream with 2 s of chunks completes; socket and token gone; runtime tree gone) `/// Verifies: REQ-DMN-009/AC1, REQ-PRX-012/AC1`; `preload_profile_loads_at_startup` and `no_preload_reports_on_first_request` `/// Verifies: REQ-DMN-012/AC1, REQ-DMN-012/AC2`; `daemon_accepts_within_startup_budget` (spawn → first `/healthz` 200 ≤ `STARTUP_MS`, managed fake with slow `/health`, so runtime wait is outside) `/// Verifies: REQ-NFR-004/AC1`; `restart_after_sigkill_reuses_stale_socket_and_lock`.
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS + SV. **Step 5:** Commit `T3.8: single instance, SIGTERM drain, preload_profile`.

### Task 9: T3.9 — systemd units and operations doc

**Files:** Create `examples/systemd/saltnitor.service` (user unit: `ExecStart=%h/.cargo/bin/saltnitor daemon`, `Restart=on-failure`), `examples/systemd/saltnitor-system.service` (`User=`, `After=network-online.target tailscaled.service`, `Wants=network-online.target`, `RuntimeDirectory=saltnitor`, `RuntimeDirectoryMode=0700`, `Environment=XDG_RUNTIME_DIR=/run`), `docs/operations.md` (install, `loginctl enable-linger`, why a user unit cannot order after `tailscaled.service`, managed vs external, the G3 switch-over steps from design §13, recovery). Modify `README.md` (quick start: daemon + tui), `CLAUDE.md` §3/§4 (new commands and diagram; ≤ 220 lines).

- [ ] **Step 1:** `systemd-analyze verify --user examples/systemd/saltnitor.service` and `systemd-analyze verify examples/systemd/saltnitor-system.service` → expected: no output, exit 0 (an `ExecStart` path warning for a binary not installed on this host is acceptable only if documented in the commit message).
- [ ] **Step 2:** Commit `T3.9: systemd units, operations doc` (`Refs: REQ-SVC-004, REQ-DOC-002, REQ-DOC-004`).

### Task 10: T3.10 — Disconnect resilience

**Files:** `tests/daemon_disconnect.rs`.

- [ ] **Step 1:** Tests (daemon + managed fake with slow stream): `sigkill_tui_mid_stream`, `sigkill_cli_mid_command` (SIGKILL `saltnitor status` 20 times at random points of its run), `sigkill_admin_events_reader` (raw UDS reader of `/admin/events`), `drop_sse_client_mid_stream` — each: the inference stream completes byte-exact, `daemon_state` and runtime PID unchanged, `tasks` all `running`. `/// Verifies: REQ-DMN-005/AC1, REQ-DMN-006/AC1`
- [ ] **Step 2:** Run. Expected PASS if Tasks 2–8 are right; if any FAIL, fix the daemon (systematic-debugging), never the test.
- [ ] **Step 3:** Commit `T3.10: disconnect resilience tests`.

### Task 11: T3.11 — Structured logging

**Files:** Create `src/daemon/logging.rs`. Modify `Cargo.toml` (`tracing`, `tracing-subscriber` with `env-filter`, `fmt`; justify in commit, REQ-ARCH-008; check `cargo deny check`), every `println!/eprintln!` under `src/daemon/**` and `src/runtime/**` → `tracing` macros with fields.

**Interfaces:** `logging::init(default: &str /* "saltnitor=info" */)` — `EnvFilter::try_from_default_env()` else default; no ANSI when stdout is not a TTY; no timestamps when `JOURNAL_STREAM` is set (journald adds them).

- [ ] **Step 1:** Test `rust_log_filter_is_honored` (`tests/daemon_logging.rs`): daemon with `RUST_LOG=saltnitor=debug` prints the debug line `listeners bound`; with `RUST_LOG=saltnitor=warn` it prints neither that nor the info `daemon ready`. `/// Verifies: REQ-DMN-010/AC1`
- [ ] **Step 2:** FAIL. **Step 3:** implement. **Step 4:** PASS + SV. **Step 5:** Commit `T3.11: tracing in the daemon with RUST_LOG filter`.

### Task 12: Gate G3 preparation

- [ ] **Step 1:** `scripts/gate.sh G3` → rows 2, 4 PASS; `cargo test --test acceptance --locked` (all, including `g3_`) PASS.
- [ ] **Step 2:** Remove the T3.0 CI split (`--skip g3_` and the `continue-on-error` step) so `g3_` blocks CI (CR-9 pattern; `.github/workflows/ci.yml`, Edit tool). Commit, push, wait for CI green.
- [ ] **Step 3:** Write `docs/specs/vnext/evidence/G3.md` with the automated rows and the D1 procedure (design §13). STOP: D1 `[HW]` and V are the operator's; never write `Verdict: PASSED`.
