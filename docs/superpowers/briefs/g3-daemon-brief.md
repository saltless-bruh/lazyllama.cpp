# Brief — G3 acceptance tests (T3.0)

You are the **independent author** of the Phase 3 gate tests. You will not implement Phase 3.
Read `CLAUDE.md`, then `docs/specs/vnext/tasks.md` (T3.0 and the "Gate G3" table), then these
requirements in `docs/specs/vnext/requirements.md`: REQ-DMN-001, REQ-DMN-005, REQ-DMN-006,
REQ-DMN-007, REQ-CLI-001, REQ-CLI-003, REQ-SVC-002, REQ-TST-012, REQ-TST-014. Do **not** read the
implementation design or plan: your tests must come from the requirements and the interface below.

Phase 3 splits today's single process into a headless **daemon** (owns the proxy, the state and the
`llama-server` runtime) and **clients** (the TUI and a CLI). Today, quitting the TUI kills
everything. After Phase 3 it must not. Your tests decide whether that is true.

## The interface you may rely on (fixed by the design)

- `saltnitor daemon [--config FILE] [--allow-root]` — headless; serves `/healthz` and `/v1/*` on
  `127.0.0.1:<control_port>` and the admin API on a Unix socket. Logs to stdout/stderr.
- `saltnitor` or `saltnitor tui [--config FILE]` — the TUI client. It never serves anything itself.
  `q` quits it.
- `saltnitor status [--json] [--config FILE]` — `--json` prints one JSON object containing at least
  `daemon_state` (one of `STARTING MODEL_LOADING READY DEGRADED OOM_RECOVERY CRASHED`). Exit codes:
  `0` ok, `3` daemon unreachable (stdout then contains `OFFLINE`).
- Runtime files live in `$XDG_RUNTIME_DIR/saltnitor/` (`saltnitor.sock`, `admin.token`,
  `daemon.lock`). The daemon refuses to start if `XDG_RUNTIME_DIR` is unset. Clients find the
  daemon through the same variable plus `control_port` from the config.
- New v1 config keys: `llama_server = "<path>"` (when set, the daemon starts and owns that binary:
  **managed mode**) and `runtime_process_mode = "managed" | "external"`. In managed mode the
  daemon runs `<llama_server> --models-preset <router_ini> --models-max 1 --host 127.0.0.1 --port
  <port> [--api-key …]` and proxies to it. Existing keys keep their meaning (`port` is the runtime
  port, `control_port` the Saltnitor port, `router_ini` the preset file).
- The child inherits the daemon's environment, so `FAKE_SCENARIO` / `FAKE_RECORD` set on the daemon
  reach `fake-llama-server` when it is the configured `llama_server`.
- `GET /v1/status` is authenticated like the other `/v1/*` routes (with no `control_token`
  configured, it is open, as today).

## What to prove (files `tests/acceptance/g3_*.rs`)

1. **Headless** (REQ-DMN-001/AC1): `setsid saltnitor daemon </dev/null` with stdout/stderr to
   files (no pty) serves `GET /healthz` 200 and `GET /v1/status` with `daemon_state`.
2. **TUI quits mid-stream** (REQ-DMN-006/AC1): daemon (managed, fake runtime with a slow streaming
   reply) + a streaming `/v1/chat/completions` client + `saltnitor tui` in a pty. Send `q` while the
   stream is in flight. The TUI exits; the stream completes with all chunks; `daemon_state` is
   unchanged and the runtime PID is still alive.
3. **CLI status** (REQ-CLI-001, REQ-CLI-003): `saltnitor status --json` against a running daemon
   exits 0 with `daemon_state`; with no daemon it exits 3 and prints `OFFLINE` (and starts nothing:
   no new process remains, no listener appears on `control_port`).
4. **Client SIGKILL** (REQ-DMN-005/AC1): while one streaming chat client runs, SIGKILL a TUI (pty)
   and drop a second streaming chat client mid-stream. The first stream completes with all
   chunks; status is unchanged; the runtime PID is unchanged.
5. **No orphan** (REQ-SVC-002/AC1): managed mode with `fake-llama-server` that **forks a worker
   child** (see below). SIGKILL the daemon. Within 2 s no process remains from the runtime tree:
   check `/proc` for the router PID, the worker PID and every process in their process group.
   Also run it once with a graceful SIGTERM.
6. **Compositional** (REQ-TST-014): one flow — daemon (managed, fake runtime) + `status --json` +
   a streaming client + TUI attach then SIGKILL mid-stream; the stream completes and status is
   unchanged; then SIGKILL the daemon and no runtime process remains within 2 s.
7. **Traceability:** every test carries `/// Verifies: REQ-…/ACn`.

## Harness facts and changes you own

- `tests/acceptance/main.rs` lists one module per gate file; add yours. The harness
  (`harness.rs`) launches the binary in a pty with a throw-away `$HOME`.
- **Change `Daemon::spawn`** to launch `saltnitor daemon` (not the bare binary) and to give every
  daemon its own `XDG_RUNTIME_DIR` (a fresh 0700 temp dir; keep the path short — a Unix socket
  path must stay under 108 bytes, so use `/tmp/sn-XXXX`-style names, not deep target dirs). Test
  bodies in `g1_*.rs` stay byte-identical. Clients you start must get the same `XDG_RUNTIME_DIR`
  and `HOME` as their daemon. **Never** let a test inherit the real `XDG_RUNTIME_DIR`.
- **Fake worker:** add a scenario field to `tools/fake-llama-server` (`fork_worker: bool`, default
  `false`) that makes the server spawn one child copy of itself (marked by an env var so it does
  not fork again) which stays alive until killed, and prints `FAKE_WORKER <pid>` on stdout. Keep
  every existing scenario unchanged; add a unit test in that crate.
- `scripts/gate.sh`: add `gate_g3` in the style of `gate_g2` with the G3 rows from `tasks.md`
  (row 2 `cargo test --test acceptance --locked g3_`, row 3 `MANUAL` pointing at the T3.3 tests,
  row 4 `spec_lint.py --tests --phase P3`, D1 and V `MANUAL`), and wire `G3)` into the `case`.
- **CI:** the `acceptance` job must stay green while G3 is red by design: run the suite with
  `-- --skip g3_` as the blocking step, and the `g3_` tests in a separate step with
  `continue-on-error: true` (same pattern as CR-9 and T2.0).

## Expected red run (record it in `tests/acceptance/README.md` under "G3 red run")

At the current head there is no `daemon` subcommand: clap exits 2. So every `g3_` test fails for
that reason, and the `g1_*` tests that use `Daemon::spawn` also fail until the first Phase 3 task
adds the subcommand. Record which tests fail and why. Nothing should fail for any other reason
(a panic in your harness, a wrong path, a timeout you did not intend).

## Rules

- Files: `tests/acceptance/g3_*.rs`, `tests/acceptance/main.rs`, `tests/acceptance/harness.rs`,
  `tests/acceptance/README.md`, `scripts/gate.sh`, `.github/workflows/ci.yml` (acceptance job
  only), `tools/fake-llama-server/**` (the worker field only). Do not touch `src/`.
- Signal exact PIDs only (INV-09); never `pkill`/`killall`. Every process a test starts must be
  killed in `Drop`, even when the test fails.
- Budgets come from the spec: 2 s for orphans (REQ-SVC-002). Generous waits elsewhere, but every
  wait has a deadline.
- Work on a local branch `p3/acceptance` from `vnext`, commit with a `Protected-change:` trailer
  and `Task: T3.0`. Do not push and do not open a PR: the operator reviews the branch locally.
