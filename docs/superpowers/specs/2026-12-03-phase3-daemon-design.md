# Phase 3 — Daemon / TUI / CLI Split: Implementation Design

- **Date:** 2026-12-03 · **Spec:** `saltnitor-vnext` r2.7 · **Phase:** P3 (tasks T3.0–T3.11, gate G3)
- **Entry state:** G2 PASSED (signed 2026-12-03), `vnext` @ `4faaa21`, CI green
- **Status:** APPROVED by the operator, 2026-12-09 ("approved, native"; §12 Q1 and Q2 answered by accepting both recommendations)

This document says *how* Phase 3 is carried out. *What* Phase 3 must achieve is fixed by the Phase 3
block of `docs/specs/vnext/tasks.md` and the requirements it cites. Where they disagree, the spec wins.

---

## 1. Intent — why this phase exists

The operator's words: quitting the TUI kills the services, and reopening it more than once stresses the
PC — the whole machine gets slow and laggy, and sometimes GPU memory stays full after the model was
removed — so they have to reboot while testing models or running a model for a personal project.

**Success means:**
- Quitting, crashing or SIGKILL-ing the TUI or the CLI never stops serving. OpenCode keeps streaming.
- Opening and closing the TUI any number of times starts nothing new on the host: no second proxy, no
  second set of pollers, no extra `journalctl`, no reload of the model.
- When the daemon itself dies, the `llama-server` it started dies within 2 s and its VRAM is freed.
- The operator can check on the system over SSH with `saltnitor status` without opening the TUI.

This is also the foundation for Phase 4, where the operator wants to swap between llama.cpp builds
(upstream and forks such as Codacus). The spec allows runtime switching only in managed mode
(REQ-RT-019/AC2), which is built here.

## 2. Goals, non-goals, anti-goals

**Goals (the P3 tasks):** a headless daemon that owns state, the proxy and the runtime (T3.2, T3.5);
an admin API over a Unix socket and loopback HTTP (T3.3) with an event stream (T3.4); the TUI as a
pure client (T3.6); a CLI (T3.1, T3.7); single instance, graceful shutdown, startup residency (T3.8);
systemd units and an operations doc (T3.9); disconnect resilience (T3.10); `tracing` logs (T3.11).

**Non-goals (later phases, do not build):** multiple runtimes, runtime switching, config v2, generated
presets, `--no-models-autoload` (P4); NVML, oracle v2 and the external-VRAM fix BD-13 (P5); scheduler,
leases, the TUI hot-swap oracle fix BD-19, mid-stream eviction BD-23 (P6); remote listeners (P9).

**Anti-goals — failure even if the tests pass:**
- A client that starts anything long-lived. If the TUI or CLI spawns a poller, a listener, a child
  process or a daemon of its own, the phase has failed (REQ-TUI-001/AC2, REQ-ARCH-005).
- An orphan. Any path where the daemon exits and a `llama-server` keeps running.
- A TUI that looks or behaves differently. Every existing snapshot passes unchanged (REQ-MIG-007/AC3).
- A design that assumes "exactly one runtime child forever" in its types. See §11.

## 3. Constraints

- One binary, `saltnitor`, with subcommands. `saltnitor` with no subcommand means `tui` (T3.1).
- No new crates for transport: axum 0.8.9 already implements `Listener` for `tokio::net::UnixListener`,
  reqwest 0.13.5 has `ClientBuilder::unix_socket`, tokio's `UnixStream::peer_cred()` gives the peer
  UID, rustix (already a dependency) gives `flock`, `prctl(PR_SET_PDEATHSIG)` and process groups once
  its `fs` feature is enabled. The only new crates are `tracing` and `tracing-subscriber` (`env-filter`)
  for T3.11, justified in that commit (REQ-ARCH-008).
- §6 parameters used here: `shutdown_grace_ms` 30 000, `timeouts.health_probe_ms` 2 000,
  `timeouts.model_load_ms` 300 000, `nfr.startup_ms` 2 000, `nfr.tui_input_latency_ms` 100,
  `process.term_grace_ms` (existing). No literal timing numbers in `src/` (INV-04).
- The P2 structure rules still hold: ≤ 400 lines per file before tests, ≤ 100 lines per function,
  `main.rs` ≤ 150 lines, no vague module names, `tui-boundary` guard.
- Tests use `fake-llama-server` only. Nothing touches the live router, systemd units or the GPU.

## 4. Architecture

```
BEFORE (v0.2, one process)                     AFTER (v0.3)
┌──────────── saltnitor ────────────┐          ┌──────────── saltnitor daemon ─────────────┐
│ TUI · key poller                  │          │ proxy :8765 (/v1/*, unchanged)            │
│ hw / journal / models / audit     │          │ admin API (/admin/*) on UDS + loopback    │
│ proxy :8765                       │          │ state machine · event bus (broadcast)     │
│ dispatch → kill / restart / tuner │          │ hw / journal / models / audit producers   │
└───────────────────────────────────┘          │ runtime manager ─▶ guard ─▶ llama-server  │
                                               │   (managed mode; see §9)                  │
                                               └───▲──────────────▲───────────────▲────────┘
                                                   │ UDS / loopback│               │ HTTP :8765
                                           saltnitor tui    saltnitor status   OpenCode
                                           (key poller only) (one request, exit)
```

### 4.1 Module layout (new and changed paths)

| Path | Owns |
|---|---|
| `src/cli/{mod,args,status,config_check,service,process,model,profile,output}.rs` | clap tree, `--json`, `NO_COLOR`, exit codes; replaces `src/cli.rs` |
| `src/daemon/{mod,server,state,admin,events,lock,shutdown,logging}.rs` | daemon entry, listeners, `daemon_state`, `/admin/*`, SSE bus, single-instance lock, drain, `tracing` |
| `src/runtime/{mod,process,guard,health,logs}.rs` | managed child: spawner thread, `runtime-guard` subcommand, supervision, health wait, log ring buffer |
| `src/client/{mod,transport,events}.rs` | admin client used by both TUI and CLI: UDS-then-loopback, typed calls, SSE reader |
| `src/tui/**` | unchanged screens; `dispatch.rs` now calls `client::*`; a new `tui/bridge.rs` turns daemon events into the existing `Event` enum |
| `src/service/systemd.rs` | external mode only (unit control, `sudo -n` only for system units) |

`startup.rs` splits: the producer and proxy start-up moves into `daemon::run`; the TUI start-up becomes
`tui::run_client`. `src/main.rs` stays a dispatcher.

## 5. Daemon

**State (`daemon/state.rs`).** `daemon_state` is the Appendix E machine, written as a pure transition
function `next(state, input) -> Result<State, Illegal>` with every edge tested (T3.2):
`STARTING → READY`; `READY ⇄ MODEL_LOADING`; `MODEL_LOADING → OOM_RECOVERY → MODEL_LOADING → READY`;
`READY | MODEL_LOADING → DEGRADED → READY`; any `→ CRASHED`; `CRASHED → STARTING` (manual start only).
In P3, `OOM_RECOVERY` is reachable only through the fake runtime's OOM scenario; its fallback policy is
"retry the same profile once", nothing smarter (P5/P6 own fallbacks).

**Status.** `GET /v1/status` is built from daemon state only (REQ-PRX-015/AC1): `daemon_state`,
`version`, `api_version`, `runtime` (id `"default"`, mode, commit and binary-hash prefix if known else
`null` with a reason, health), `resident` (profile, unit state, since), `telemetry`. Sections for later
phases are absent, never placeholders (AC2). P3 adds `startup_residency: "preloaded" | "on_first_request"`
(REQ-DMN-012/AC2) and `tasks: [{name, state, restarts, last_error}]` (REQ-ERR-004/AC2).

**Background tasks.** Each producer runs under a small supervisor: on failure it logs, sets the task's
status entry, and restarts with back-off where restart is safe (pollers, journal follower, port audit).
The proxy listener is not restarted; its failure makes the daemon `DEGRADED`.

**Listeners.** Bind failures at startup exit non-zero (REQ-ERR-005/AC2) — this replaces today's
`.ok()`-style tolerance. The daemon logs to stdout (journald picks it up) and never needs a TTY.

## 6. Transports and authorization

- **UDS:** `$XDG_RUNTIME_DIR/saltnitor/saltnitor.sock`, directory 0700, socket 0600 (REQ-SEC-008/AC1).
  Every accepted connection's peer UID is checked against the daemon's UID before any byte is read
  (AC2). The predicate `peer_allowed(peer_uid, daemon_uid) -> bool` is unit-tested; the real socket
  path is tested with the test process's own UID. If `XDG_RUNTIME_DIR` is unset, the daemon refuses to
  start and says why: the lock, the token file and the socket all live there. The user unit gets it
  from systemd; the system-unit example sets `RuntimeDirectory=saltnitor` (mode 0700) and
  `Environment=XDG_RUNTIME_DIR=/run`, giving `/run/saltnitor/`.
- **Loopback admin:** `/admin/*` is added to the existing loopback listener on `control_port` (8765,
  the same listener as `/v1/*`, per Appendix A and DEC-10), gated by its own auth layer that accepts
  only the admin token (REQ-SEC-007/AC1). Inference keys (`control_token*`, `client_key_env`) get 401
  there. If `host` is ever non-loopback, `/admin/*` is not registered on that listener (AC2).
- **Admin scope includes inference scope (my call):** a UDS peer or the admin token may also call
  `/v1/*` (status, models, ensure). So TUI and CLI need one credential, never the inference key. The
  reverse never holds.
- **Admin token (my call, see §12 Q1):** the daemon generates a random token at each start and writes
  it to `$XDG_RUNTIME_DIR/saltnitor/admin.token` (0600). Same-user clients read it when they have to
  fall back to loopback. No new config key, nothing to rotate, nothing in `config.toml`.
- **Root:** the daemon refuses UID 0 unless `--allow-root` (REQ-SEC-010/AC2).

### 6.1 Admin API (all JSON; errors use the existing envelope)

| Route | Replaces today's TUI action | Notes |
|---|---|---|
| `GET /admin/events` | the `mpsc<Event>` producers | SSE; see §7 |
| `GET /admin/processes` | inspector data | CPU and GPU process tables |
| `POST /admin/processes/{pid}/term` · `/kill` | `Terminate`, `ConfirmKill` | body carries `start_time`; the daemon re-checks identity and signals by pidfd, as today |
| `POST /admin/runtime/{start,stop,restart}` | `Service(verb)` | managed: child lifecycle; external: unit (REQ-SVC-005) |
| `POST /admin/runtime/emergency-stop` | `KillSwitch` | REQ-PROC-008: process-group SIGTERM → SIGKILL after grace; VRAM before/after in the response |
| `POST /admin/tuner/apply` | `ApplyTuner` | today's tuner path, executed by the daemon; managed mode restarts the child, not a unit |
| `POST /admin/hotswap` | `HotSwap` | today's hot-swap code, moved into the daemon unchanged (BD-19 stays until P6) |
| `POST /admin/crash-dump` | `CrashDump` | today's dump, written by the daemon via `storage::crash_dump` |

The interrogator keeps calling `/v1/chat/completions` with the inference key, as it does today.

## 7. Event stream

`daemon/events.rs` holds a `tokio::sync::broadcast` channel of `DaemonEvent` (telemetry sample, log
line, state change, request event, task status). `/admin/events` subscribes per client. When a
subscriber lags, the broadcast receiver reports `Lagged(n)`; the server sends `event: lagged` with
`{"dropped": n}` and continues — the daemon never blocks on a client (REQ-DMN-004/AC2). Capacity comes
from a named constant in `daemon/events.rs` with a comment, not a magic number in a call.

## 8. TUI and CLI as clients

**TUI.** `saltnitor tui` connects UDS first, then loopback (REQ-TUI-001/AC1). If neither answers it
shows an OFFLINE screen listing both endpoints, retries every second, and never starts a daemon (AC2).
`tui/bridge.rs` reads `/admin/events` plus an initial `/v1/status` and emits the same `Event` values the
panels consume today, so `App`, panels and every existing snapshot stay unchanged. Only the key poller
remains in the TUI process. `dispatch.rs` swaps each side effect for a `client::*` call (§6.1). On
`q`, the TUI exits and the daemon keeps running (REQ-DMN-006). F1 Overview (today's dashboard), F6
Processes (today's inspectors as a screen) and F7 Logs are added; no placeholder screens for later F-keys.
New snapshots: OFFLINE, F6, F7 — each human-approved.

**No all-in-one mode.** After P3, `saltnitor` (= `saltnitor tui`) never serves anything by itself:
the daemon must run (`saltnitor daemon`, or the user unit). The OFFLINE screen says how to start it.
This is the spec (REQ-TUI-001/AC2, REQ-ARCH-005). The operator keeps using v0.2 day to day until the
G3 switch-over, so nothing breaks for them in between.

**CLI.** `status`, `model list`, `profile list`, `service start|stop|restart`, `process list|term|kill`,
`config check`; every other REQ-CLI-001 command exits 1 with "not available in this version". `--json`
prints JSON only. Exit codes per REQ-CLI-003, with `3` and `OFFLINE` when the daemon is unreachable.
No prompts; `process kill` and `service stop` need `--yes`, otherwise exit 2 (REQ-CLI-004). No color
when stdout is not a TTY or `NO_COLOR` is set (REQ-CLI-005). The CLI uses only the documented API.

## 9. Runtime: managed and external

**Mode selection (T3.5).** New v1 keys: `runtime_process_mode = "managed" | "external"` and
`llama_server = "<path>"`. Effective mode is `managed` only when `llama_server` is set; otherwise
`external`, with a log line saying why (REQ-SVC-001/AC2). The operator's current config has neither,
so nothing changes for them until G3.

**Managed start.** The command line matches the operator's live `launch_router.sh` exactly, so the
switch-over changes who starts the process and nothing else:

```
<llama_server> --models-preset <router_ini> --models-max 1 --host 127.0.0.1 --port <router port>
               [--api-key <random per start>]
```

**The router has grandchildren — verified on the reference host.** The live `llama-server
--models-preset` router (PID 1448) forks one worker per loaded model (PID 1528818, `--alias B`, its
own port), and the *worker* holds the VRAM (3 594 MiB at the time). Both sit in the router's process
group. `PR_SET_PDEATHSIG` on the router alone would kill the router and leave the worker holding VRAM
— very likely the operator's "GPU memory stays full" symptom. So the managed tree gets a guard:

```
saltnitor daemon ──(runtime-spawner thread)──▶ saltnitor runtime-guard   (PDEATHSIG=SIGTERM, CHILD_SUBREAPER)
                                                  └─▶ llama-server router   (new process group G)
                                                        └─▶ llama-server worker per model (group G)
```

- **`saltnitor runtime-guard`** is a hidden subcommand of the same binary (no new executable). It sets
  `PR_SET_CHILD_SUBREAPER`, so any descendant whose parent dies is re-parented to the guard rather than
  to init, and starts the router in a new process group.
- **Daemon dies (any way, including SIGKILL):** the kernel sends the guard SIGTERM
  (`PR_SET_PDEATHSIG`). The guard SIGKILLs group G, then any remaining descendant it finds under
  itself in `/proc`, waits for them, and exits. Budget: everything gone within 2 s (REQ-SVC-002).
- **Graceful stop / emergency stop / restart:** the daemon asks the guard (SIGTERM to the guard); the
  guard sends SIGTERM to group G, SIGKILL after `process.term_grace_ms`, reaps, exits.
- **Trap — PDEATHSIG is per thread.** The signal fires when the *thread* that forked the guard exits.
  Tokio's blocking-pool threads exit after idle, which would kill a healthy runtime at random. The guard
  is spawned from one dedicated OS thread (`runtime-spawner`) that lives as long as the daemon. A test
  keeps the runtime up longer than the blocking-pool keep-alive and asserts it is still alive.
- **Port already in use:** before spawning, the daemon checks that the runtime port is free. If it is
  not (for example `llama-router.service` still running during the G3 switch), managed start fails
  with `RUNTIME_START_FAILED` naming the holder's PID, instead of probing someone else's server and
  calling it healthy.
- **Fake runtime:** `tools/fake-llama-server` gains a scenario that forks a worker child, like the real
  router, so the orphan tests exercise grandchildren (not protected; changed in the task that needs it).
- **Loopback only** (REQ-SEC-009/AC1). The random `--api-key` (AC2, SHOULD) is held in daemon memory
  and used for every upstream call in managed mode; `infer_bearer` stays the upstream key in external
  mode.
- **Logs:** stdout and stderr captured line by line into a ring buffer of ≥ 1 000 lines, the event
  stream and crash records (REQ-DMN-011/AC1).
- **Health:** healthy only when the process is alive and `/health` answers within
  `timeouts.health_probe_ms` (REQ-RT-016); startup waits up to `timeouts.model_load_ms`.

**External mode** keeps today's behavior: `systemctl` on the unit, `sudo -n` only for system units,
journald follower (REQ-SVC-003, REQ-DMN-011/AC2). The journal follower is now started once by the
daemon, never by the TUI, which ends the "extra `journalctl` per reopen" leak.

## 10. Lifecycle

- **Single instance (T3.8):** `flock` on `$XDG_RUNTIME_DIR/saltnitor/daemon.lock`, holding the PID. A
  second daemon exits 1 and prints the running PID and socket path (REQ-DMN-008).
- **SIGTERM/SIGINT:** stop accepting, let in-flight requests finish for up to `shutdown_grace_ms`,
  abort the rest (REQ-PRX-012), stop the managed child (group SIGTERM, then SIGKILL), flush, remove
  the socket and token file (REQ-DMN-009).
- **Startup residency:** new v1 key `preload_profile` (P4's migration maps it to
  `daemon.preload_profile`); if set, the daemon ensures it at startup, else models load on first
  request; status says which (REQ-DMN-012).
- **Startup time:** measured from process start to the first accepted `/healthz` (REQ-NFR-004).
  Listeners bind first; the runtime spawn, health wait and any preload run afterwards in the
  background, so they are outside the budget.
- **Logging (T3.11):** `tracing` throughout `src/daemon/**`, journald-friendly format, `RUST_LOG`
  filter honored.
- **systemd (T3.9):** `examples/systemd/saltnitor.service` (user unit, `Restart=on-failure`) and
  `saltnitor@.service`-style system unit with `User=` and `After=network-online.target
  tailscaled.service`; `docs/operations.md` covers lingering and why a user unit cannot order itself
  after `tailscaled.service`.

## 11. Forward compatibility (not built in P3)

The operator wants, after P3, an embedding and a reranker model resident on CPU/RAM alongside the main
GPU model. That needs a CR against DEC-03 and NG-11 and is not part of this phase. P3 only avoids
making it expensive: the runtime manager holds runtimes in a map keyed by a runtime id (P3 always has
exactly one, `"default"`), and status reports `runtime` as one object whose type can become a list
later. Nothing else is built for it.

## 12. Questions for the operator (answered 2026-12-09: both recommendations accepted)

1. **Loopback admin token.** My call above is a per-start token file in `$XDG_RUNTIME_DIR` (0600),
   with no config key. The alternative is a configured admin key (`[[security.keys]]` with
   `scope = "admin"` is a v2 SHOULD, REQ-SEC-*). Is the token file acceptable?
2. **New v1 config keys.** P3 adds `runtime_process_mode`, `llama_server` (named by T3.5) and
   `preload_profile` (my name; T3.8 needs a key and none is named). Approve `preload_profile`?

## 13. Testing and the gate

- **T3.0** goes to an independent author with a brief (as in P2): the black-box G3 tests from the task,
  plus one compositional flow — daemon + fake runtime (managed) + CLI `status` + a streaming client +
  TUI attach and SIGKILL mid-stream; the stream completes, status is unchanged, then daemon SIGKILL
  and no runtime process remains within 2 s.
- **Orphan tests** use `fake-llama-server` as the managed binary and check `/proc` for any surviving
  process in the child's process group.
- **TUI** snapshot tests run against fixed fake data; the bridge is tested by feeding recorded SSE.
- **G3 D1 `[HW]`, with the operator:** stop `llama-router.service` (leave it installed and enabled for
  fallback), set `llama_server` and `runtime_process_mode = "managed"`, start the user unit, attach and
  detach the TUI, run `saltnitor status` over SSH, kill the daemon and confirm VRAM is released.
  Retiring `llama-router.service` for good is the operator's step after G3 passes.

## 14. Left to the builder

File-internal structure; the exact JSON field names inside `tasks` and event payloads (documented in
the API reference); the SSE capacity constant; the back-off schedule for restarted tasks; how the
OFFLINE screen is laid out within the existing visual style.
