# Operating LazyLlama

LazyLlama (unreleased, after 0.3.0) is one binary with three roles:

```
lazyllama daemon ──owns──▶ proxy :8765 (/healthz, /v1/*, /admin/*)  +  socket $XDG_RUNTIME_DIR/lazyllama/lazyllama.sock
      │                    state · telemetry · logs · event stream
      └──(managed mode)──▶ lazyllama runtime-guard ──▶ llama-server router ──▶ one worker per loaded model
lazyllama tui      ──client──▶ the daemon (socket, then loopback)   quitting it stops nothing
lazyllama status … ──client──▶ the daemon (works over SSH)          see docs/cli.md
```

The daemon must run before the TUI or the CLI can do anything. A TUI without a daemon shows
`OFFLINE` and retries every second; it never starts one.

## Runtime ownership: managed or external

| `config.toml` | Mode | Who starts `llama-server` |
|---|---|---|
| a default runtime (`daemon.default_runtime`, or the only `[runtimes.<id>]` table) | managed | the daemon, with `--models-preset <preset> --models-max 1 [--no-models-autoload] --host 127.0.0.1 --port <port> --api-key-file <0600 file with a random per-start key>` |
| no runtime, or a v1 file with no `llama_server` | external | your systemd unit (for example `llama-router.service`); the daemon uses `systemctl` and follows its journal |
| `daemon.runtime_process_mode = "external"` | external | as above, even with a default runtime |

In external mode the daemon spawns nothing: no runtime, no guard, no helper, and it opens no runtime
port. `service start|stop|restart` run `systemctl --user <verb> <unit>` for a user unit and
`sudo -n systemctl <verb> <unit>` for a system unit, and the daemon follows the unit's journal.

- **Capabilities and fingerprint** are those of the configured binary: the `server` of the default
  runtime, when `runtime_process_mode = "external"` and a runtime is configured. The daemon runs only
  its `--help` and `--version` (bounded by `STARTUP_MS`, hermetic env), on the first
  `runtime list`, crash dump or `profile derive-baseline` and never at start, and keeps the result
  until the files or the runtime's `env`, overrides, `root`, `repository` or `branch` change.
  A failed probe is not kept. `/v1/status.runtime` shows the commit and hash prefix only from a
  probe that already ran.
  They describe **that file, not what the unit runs**: the unit may run another binary. Nothing is
  read from the unit or from a running process. They do not change which profiles are available.
  With no runtime configured, both are null and the reason says that no binary is configured.
  With several runtimes and no `daemon.default_runtime`, the reason names that key.
  `profile derive-baseline` works from the capabilities of the profile's configured binary.
- **Unavailable:** `runtime_switching`, `profile_apply`, `env_control` and `pid_ownership`.
  `/v1/status.unavailable_features` and `runtime list` give each with its reason (the list is empty
  in managed mode). `runtime use` and `profile apply` are refused with `ENDPOINT_NOT_SUPPORTED`.
- **Helpers** (`[helpers.*]`) are not started in external mode. `/v1/status.helpers` shows each as
  `{"role", "state": "unavailable", "reason": "unavailable: external mode", "pid": null, "port"}`.

In managed mode the runtime, and each [helper](runtimes.md#helpers), lives under `lazyllama runtime-guard`. If the daemon dies for any
reason (including `kill -9`), the guard kills the router **and its per-model workers** within
2 s, so no process keeps holding VRAM. `lazyllama service stop --yes` and Ctrl+K (confirmed with `y`) stop it on
purpose; the emergency stop reports VRAM before and after.

`<preset>` is the `router_ini` of a v1 config that sets one (read only: the daemon never writes it).
Otherwise the daemon generates it from the profiles into
`$XDG_STATE_HOME/lazyllama/presets/<runtime>-<env hash>.ini` (sorted keys, atomic write, one `.bak`).
Before each start the daemon reads the runtime's `--help`. `--no-models-autoload` is passed only when
the help lists it, so a request never loads a model; the ensure path loads through `POST /models/load`.
A runtime whose help lists no `--models-preset` runs one model with `--alias <profile id>` instead.
A default runtime with no router (single-model mode) serves one profile per process:

- With `daemon.preload_profile` naming a served profile of it, the daemon starts it with that
  profile. `startup_residency` is `preloaded`, or `preload_failed` with the reason.
- Without it, nothing starts with the daemon. The state is `READY`, the health is not known and
  `startup_residency` is `on_first_request`. The first request for a served profile of that
  runtime (chat, `/v1/ensure`, `/v1/ensure/stream`) asks the oracle, starts the runtime and
  then serves the request. A request does not start another runtime, and after `service stop`
  or an emergency stop it starts nothing.
- `runtime use <id>` and `service start` take `preload_profile` when it is a served profile of
  that runtime, else its only served profile. With more than one and no `preload_profile` they
  are refused.
- A stop also wins while a command shows what it would do: `runtime use`, `profile apply` and
  `runtime validate` then change nothing and exit 5. In the TUI, a change that you confirm
  (restart, tuner apply, reload of a model) does nothing after a stop that came after the prompt
  opened. The preview or the prompt has a stop mark, and the change carries it. A stop counts
  also when the runtime was already stopped. A restart or a validation that LazyLlama makes for
  its own work is no stop.
- A stop or an emergency stop wins at any time, also during the daemon's first look at the
  runtime: status says `stopped`, and no request starts it.
- One request-driven start that fails ends the wait. Later requests get an error until you
  start the runtime (`lazyllama service start`, `profile apply` or `runtime use`).
- A request for another served profile of the running runtime restarts the process with it,
  after the oracle's check and once no stream is active. A refused or failed restart is that
  request's error: it is never answered by the model that ran before.
- The hot-swap changes nothing on such a runtime: for another profile it says to run
  `lazyllama profile apply <id>`.

The files that LazyLlama generates and that can hold a credential (router presets, validation
records, crash dumps, the console history) are readable by their owner only. A backup of your own
config or router INI, and a config that `config migrate` or the tuner rewrites, keep the mode
that your file has: if it holds a credential, run `chmod 600` on it and on its `*.bak*` files.

Every load the daemon makes (a request, `ensure`, the preload, the hot-swap) is recorded as its own; a
router that refuses a request for an unloaded model is asked through `POST /models/load` instead, and
a load that is not READY at `timeouts.model_load_ms` is an error (`RUNTIME_START_FAILED`). On each
health tick (while READY) a model that the router holds but the daemon did not load is logged as an
anomaly, sets `DEGRADED` for that tick and is unloaded with `POST /models/unload` for that model id.
The generated preset carries each profile's typed params and its `extra_args` (`--flag value` becomes
`flag = value`, a bare flag `flag = true`; a list param is joined with commas). A setting the preset
cannot carry (a stray value in `extra_args`, the same key twice, a param whose flag the runtime has
not been probed for) stops the start with an error that names it.

A new build reaches a runtime through validation and promotion: see [runtimes](runtimes.md).
The running runtime keeps the executable, capabilities and fingerprint that it was started with.
After a config reload that moves its `server`, `pending_restart` lists `runtimes.<id>.server` and
`runtime list` shows the running build beside the configured one. `lazyllama service restart`,
`service start` after a stop, or `runtime use <id>` start the configured file, and the log then says
that the executable differs from the one that ran before. A model reload (`profile apply`) and the
restore after a validation stay with the running executable.

A rebuild at the same path is different, because the old file is gone. The first `profile apply`
after it restarts the runtime, the preview and the tuner prompt say so, and the restore after a
validation starts the new file.

Once the runtime is healthy, the daemon also asks its API once (`GET /models`, `GET /metrics`,
with its key). `runtime list` shows the result with provenance `probe:api`, a log line says it,
and no command line changes because of it.

Before each start the daemon probes the runtime (REQ-RT-003): `--help` and `--version` run with the
runtime's own hermetic env and the `STARTUP_MS` budget (a probe that does not answer is killed, and the
start fails with `RUNTIME_START_FAILED` and the reason), the `moe_trace` executable is looked for, and
the server file and the `libggml*`, `libllama*` and `libmtmd*` files next to it are read for the env names of the
registry. Each capability keeps its provenance (`probe:help`, `probe:binary`, `probe:api`, `override`)
and the evidence line. `[runtimes.<id>] capability_overrides = { cpu_moe = true }` sets a capability
with provenance `override`; a name that is not a capability is a config error. Flags are written with
the spelling the probed help lists: a flag that the help lists only as a removed argument (for example
`--draft-max`, now `--spec-draft-n-max`) is never written.

Before a runtime is started, each profile it will serve is validated against the probed
capabilities and the `--help` flag set (REQ-RT-008). A typed param that needs a capability (for
example `spec_type` needs `mtp`, `moe_cache_capacity` needs `moe_cache`) is valid when the capability
is present, from the probe or from `capability_overrides`. Every other typed param, and every flag in
`extra_args`, must be listed by the help (a removed argument counts as not listed); the router preset
keys `stop-timeout` and `load-on-startup`, which the help cannot list, are allowed in router mode.
If any check fails, the start stops with `RUNTIME_CAPABILITY_MISSING` that lists them all, and no process is spawned.
Only flag names are printed, never their values. In router mode a sampler flag in `extra_args`
(`--temp`, `--top-k`, ...) is rejected too: router presets ignore sampler settings, so set them
per request.

A profile is available when its runtime binary is an executable file and its model file starts with
the `GGUF` magic bytes. The daemon starts either way (REQ-CFG-006/AC2): an unavailable profile
(`RUNTIME_NOT_FOUND` / `MODEL_NOT_FOUND`) is left out of `/v1/models` and listed with its reason in
`/v1/status` under `unavailable`. So is a profile that validation refuses on a probed runtime
(`RUNTIME_CAPABILITY_MISSING`). When an external router owns the models (`router_ini`, or
`router_base` with no runtime managed here), model files are not judged. A profile with
`serve = false` is also left out, and a request for it (chat, `/v1/ensure`, `/v1/ensure/stream`)
gets 404 `MODEL_NOT_FOUND`. A config reload applies `serve` and model path changes at once.

`/v1/status.unavailable` is always a list (empty when every profile is usable). If the availability
check itself cannot finish (its blocking task was lost), the status has no `unavailable` key and
carries `unavailable_error` with the reason instead: an absent list means "not measured", never
"none". The capability judgement uses the capabilities of the last probe, which stay until the next
runtime start: a changed `server` path or a rebuilt binary is judged only after the runtime is
restarted. Until a runtime has been probed, its profiles are not judged for capabilities.

The runtime starts with a hermetic environment (REQ-RT-021): only `PATH`, `HOME`, `LANG`, `LC_*` and
`TZ` from the daemon, then the runtime's `env` table, then the profile's `process_env` (later wins).
Anything else set in the daemon's environment (for example `CUDA_VISIBLE_DEVICES` in a systemd unit)
does **not** reach the runtime: list it in `[runtimes.<id>.env]`. `LLAMA_ARG_*`, `GGML_*` and
`MOE_*` in the daemon environment are dropped and logged once as a warning.

A managed start fails with `RUNTIME_START_FAILED … held by pid N` when the runtime port is
busy — usually because the external unit still runs. Stop it first.

The runtime is healthy, and is sent the upstream key, only while the process that listens on its
port belongs to its own process tree. The daemon asks `ss` (package `iproute2`) on each health
probe, also when `/health` fails. A change is seen at the next probe, not at once. If another
process took the port, the runtime is ended and the log and status say
`RUNTIME_START_FAILED … is served by pid N` (or `… names no process` for another user's process).

If `ss` cannot tell (it is missing or fails, or it lists no listener), a starting runtime does not
become healthy. For a healthy runtime one such lookup already shows it unhealthy in status and
the daemon DEGRADED, but requests still go to it. A second one in a row stops them: nothing is
sent to the runtime. A new request waits until a lookup shows the runtime's own listener again: up
to `model_load_ms` for each start of the runtime, and twice that for all the starts it waits for. A
model load under way keeps its lock and goes on then; it ends when the runtime crashes, is stopped
or is replaced, or at its own time limit. The log says why, once for each change.

## Install as a user unit (recommended)

```bash
cargo install --path .                       # → ~/.cargo/bin/lazyllama
mkdir -p ~/.config/systemd/user
cp examples/systemd/lazyllama.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now lazyllama
loginctl enable-linger "$USER"               # keep it running after logout; start at boot
journalctl --user -u lazyllama -f            # logs (RUST_LOG filters them)
```

**Lingering.** Without `enable-linger`, systemd stops user units when your last session ends
and starts them only when you log in. With it, the daemon starts at boot and survives SSH
logouts — which is what a headless inference box needs.

**Stopping drains.** Both units set `KillMode=mixed`: `systemctl stop` sends SIGTERM to the
daemon only. The daemon finishes the streams in flight (up to `shutdown_grace_ms`, 30 s), then
stops the runtime (SIGTERM, SIGKILL after `process.term_grace_ms`). `TimeoutStopSec=45` covers
both; after it systemd sends SIGKILL to every process in the unit. Without `KillMode=mixed`,
systemd would SIGTERM llama-server at once and cut the streams. If you installed the unit
before v0.3.0's G3 fix, copy it again and run `systemctl --user daemon-reload`.

**Why a user unit cannot wait for Tailscale.** A user unit runs in your user's systemd manager,
which cannot see or order itself after system units such as `tailscaled.service`. `After=` on
a system unit from a user unit is silently ignored. So a user-unit daemon may start before
Tailscale has an address; the remote listener (P9) therefore retries its address detection
instead of relying on unit ordering (REQ-REM-003/AC2). If you need strict ordering, use the
system unit below.

## Install as a system unit

`examples/systemd/lazyllama-system.service` runs the daemon as a normal user (`User=`) with
`After=network-online.target tailscaled.service`. It sets `RuntimeDirectory=lazyllama` and
`Environment=XDG_RUNTIME_DIR=/run`, so the socket is `/run/lazyllama/lazyllama.sock`. Clients
of the same user must export `XDG_RUNTIME_DIR=/run` to find it (or they fall back to loopback,
which needs the admin token in that directory too). The daemon refuses to run as root unless
`--allow-root`.

## Switching from `llama-router.service` (the G3 host check)

1. Stop the old unit and leave it installed for fallback: `sudo systemctl stop llama-router`.
2. In a v2 `~/.config/lazyllama/config.toml`, add a runtime and name it:
   - `[runtimes.main]` with `type = "llama.cpp"` and `server = "<path to llama-server>"`
   - `daemon.default_runtime = "main"` and `daemon.runtime_process_mode = "managed"`
   - In a v1 file, add `llama_server = "<path>"` and `runtime_process_mode = "managed"` instead.
3. `lazyllama config check`, then start the user unit.
4. `lazyllama status` (also over SSH); open and quit `lazyllama tui` a few times — nothing
   restarts, a stream in OpenCode keeps going.
5. `kill -9 "$(systemctl --user show -p MainPID --value lazyllama)"` must leave `nvidia-smi` with no `llama-server` within 2 s.
6. Fallback: stop the user unit, `sudo systemctl start llama-router`.

Retire `llama-router.service` only after G3 passes.

## Switching runtimes while requests run

`lazyllama runtime use` and `lazyllama profile apply` wait for the active streams to end (see
`docs/cli.md`). So does an apply from the tuner, and a client's request for a profile of another
env group. `service restart`, `service stop` and the TUI
hot-swap do not wait: they interrupt. The TUI asks before each of these and before a tuner apply
(`R`, `X`, Ctrl+K, hot-swap Enter, tuner Enter). The prompt shows the active and queued request counts; only `y` proceeds.
`y` does nothing until the counts are on screen. If they cannot be fetched, the prompt shows
`n/a` and `y` proceeds.

A forced switch frees each stream's slot and upstream connection at once, also when the client
stopped reading. A switch without `--force` waits for such a client until it is given up after
300 s (see [Limits](#limits)). `service stop` or Ctrl+K cancels the waiting switch.

Ctrl-C during that wait cancels the change, except for an apply from the tuner, which runs to its
end from the start. Once a change has begun (a restart, a switch, a promotion, a
`derive-baseline`, an emergency stop) it runs to its end, also when the client goes away. A daemon
that is stopping waits up to `shutdown_grace_ms` for such a change, and starts no runtime. A model
load for a request runs to its end too, under the load lock. In managed mode `service stop` ends
it; in external mode only the load's own time limits do.

## Changing a profile from the tuner

The tuner (`t` or `F4`) writes the profile's TOML, in `config.toml` or `profiles/<id>.toml`,
whichever defines it. It keeps every other byte and the file mode, and keeps one copy of the old
file as `<file>.bak`. Then:

- the resident profile is reloaded (the runtime restarts for a process-scope value); the apply
  waits for active streams;
- for any other profile no running model changes: the values take effect at its next load;
- if the runtime cannot be brought to the new values, the answer says `written` and `NOT applied`,
  with the reason and the backup path. Press `Enter` again to retry, or copy the backup over
  the file and run `lazyllama config reload` to go back;
- on a runtime with no router every change of what the process is started with restarts it. A
  `profile apply` of the profile that already runs unchanged does nothing and says so.

The tuner is read-only for a v1 config (run `lazyllama config migrate` first), in external mode,
and when a v1 config names your own `router_ini`.

## Limits

These are fixed values, not config keys. The TCP listener (`127.0.0.1:<port>`) has the first three.
The Unix socket has none of those three, so an operator can reach `/admin` when the TCP listener is full.

| Limit | Value | What the client sees |
|---|---|---|
| Open TCP connections | 256 | A further connection is not accepted: it waits in the kernel backlog until one closes. |
| Time to receive a request head | 10 s | The connection is closed, without an answer. |
| Kept-alive connection with no next request | 120 s | The connection is closed. |
| A request body that sends no data | 30 s | 400 `REQUEST_INVALID` ("the request body stopped arriving"), then the connection closes. On TCP and on the Unix socket. |
| Request bodies in memory, all requests together | 256 MiB | 503 `MODEL_BUSY` with `Retry-After`, for chat, embeddings and rerank. |
| A client that takes no data of an answer | 300 s | The connection is reset: the answer is visibly unfinished. |

The 10 s run from the open of a new connection to the end of its first request head, and for each
later request from its first byte to the end of its head. The 120 s run from the end of an answer
to the first byte of the next request. A client with a connection pool opens a new connection
after that; a request that it sends at the moment of the close is lost, and it has to send it
again. Neither time cuts a request body, an answer, a stream or a long load.

One unfinished head can have up to 120 s instead of 10 s. This occurs when a client sends the next
request before it has the answer (pipelining), and the start of that request reaches the daemon
together with the request before it. The daemon cannot see that the next head has begun. If the
daemon answers before it has the whole request body, and does not read the rest (for example
401), it closes the connection.

The TCP listener speaks HTTP/1 only. Earlier builds also answered HTTP/2 without TLS
("prior knowledge"), which the head time would not limit.

The 30 s of a request body start again with each piece that arrives, and there is no limit on the
whole upload: a slow upload that still sends is not ended. The time runs only while the daemon
reads the body. What an ended body had counted is free again at once. A chat, embeddings or
rerank body that cannot be read for another reason, for example a malformed chunk, gets 400
`REQUEST_INVALID` with that reason.

A body counts as it arrives, not by its declared `Content-Length`, and until the daemon has let
it go: after the runtime or helper answered, or when the request ends in any other way. A refused
body is read to its end and thrown away, so that the client sees the answer. If `max_body_bytes`
is set above 256 MiB, a single request larger than 256 MiB gets this 503, not a 413.

The 300 s run only while the daemon has data that the client does not take, and start again with
each piece that it takes: a slow client that still reads is not cut, and an event stream with
nothing to send (`/admin/events`, a long load on `/v1/ensure/stream`) stays open. On TCP the limit
covers every answer. While the runtime or helper still sends an answer to chat, embeddings or
rerank, the daemon also frees the request's slot, closes its upstream connection and logs
`UPSTREAM_STREAM_ABORTED request_id=... client stopped reading`; nothing is added to the answer.
The Unix socket has no timer on its connections: the slot of such a relayed answer is freed the
same way, and the connection ends when the client reads again.

The 256 MiB count the bytes of the request bodies. A buffer that grows while a body arrives can
hold up to about twice that, so the daemon's memory use can be higher than the limit.

## Reloading the config

`lazyllama config reload`, SIGHUP (`kill -HUP <daemon pid>`) and
`POST /admin/config/reload` all run the same reload. The daemon loads the file again with the
startup loader and checks it in full (profiles, key secrets). An invalid file changes nothing:
the running config stays, `lazyllama status` shows `config.last_error`, and the CLI exits 2.
A valid file applies and bumps `config.revision`. These changes are live at once:
`[[security.keys]]`, `security.require_auth`, `daemon.fallback_profile`, and the `serve`,
`est_vram_gb`, `est_ram_gb`, `description` and `tags` keys of a profile.

`config.pending_restart` lists changed settings that the reload did not apply: the other
`daemon.*` keys, `upstream.*`, `oracle.*`, the other profile keys and added or removed profiles,
the control-token and client-key settings, v1-only keys, added, removed or changed helpers, the
`server`, `env` or `capability_overrides` of a runtime that a running helper was started with,
and the active runtime's `server`, `env`, `preset_globals` and `capability_overrides`. In managed mode it
also lists a new `[runtimes.<id>]`. In external mode it lists no `runtimes.*` setting. Changed
`preset_globals` leave the list when the router confirms a reread preset. A listed profile key needs no
daemon restart: `lazyllama profile apply <id>` gives it to the runtime. Pending is relative to
the config the daemon started with, with one exception. In managed mode, once a runtime was
started, a profile entry is listed exactly while the running process holds other values than the
config: the values of its last start, or of a preset that its router confirmed. A profile that
the process does not serve (another runtime or env group, or no router and another profile) is not
listed, and no profile is listed while no runtime runs. A profile that the process holds stays listed
when the config moves it to another env group or runtime. With your own `router_ini` the
process holds no profile, and the list is relative to the daemon start.
[configuration](configuration.md) says what applies each key.

With `require_auth = true` (the v2 default) a request needs a valid credential even when no key
is left. Each request's log line carries `client=<label>`, and `helper=<id>` for a
[helper request](runtimes.md#helper-routes). `lazyllama config reload` reaches the
daemon by its socket even when the file on disk is invalid, so the daemon's error text is what
you see.

## Recovery

| Symptom | Do |
|---|---|
| `/v1/embeddings` or `/v1/rerank` answers 503 | the helper is not ready: the message gives its state and reason ([helper routes](runtimes.md#helper-routes)) |
| a helper is `unavailable` or `restarting` | `lazyllama status --json` gives its `reason`; the daemon log has its output under `helper:<id>` ([runtimes](runtimes.md#helpers)) |
| `lazyllama: daemon already running (pid N, socket S)` | one daemon per user; use the running one, or stop it (`systemctl --user stop lazyllama`) |
| `XDG_RUNTIME_DIR is not set` | run from a login session, or use the units above |
| a command prints `OFFLINE` and "did not answer within … s" (exit 3) | the daemon runs and is slow or stuck: after a read, try again; after an action, the daemon may still complete it, so look as the next row says before you send it again. Then see `journalctl --user -u lazyllama`. The first `runtime list` after a new binary probes and hashes it |
| a command says "the result is unknown" | the answer of a change was lost (exit 1, or 3 after a time limit). Before you send it again, look where the message says. A parameter change: `lazyllama profile show <id>`. A derived baseline: `lazyllama profile list`. A promotion: `lazyllama runtime list`. A validation: a new file in `validation/` under `storage.data_dir` (default: the state directory), and `lazyllama status`. A hot-swap: `lazyllama status`, where the model is under `resident` once it is loaded; until then the load may still be in progress, and after a failed load `resident` names the old model only while the router still lists it. A crash dump: `lazyllama_crash_<time>.txt` in `crash/` under `storage.data_dir` (default: the state directory). A process signal: `lazyllama process list`. Any other change: `lazyllama status` |
| a command says "could not be read" | the daemon's answer was cut off or is not JSON (exit 1): see `journalctl --user -u lazyllama` |
| `status` prints `OFFLINE` and lists the endpoints tried (exit 3) | the daemon is not running: `systemctl --user status lazyllama`, `journalctl --user -u lazyllama` |
| exit 4 (unauthorized) from the CLI over loopback | the admin token changes at every daemon start; make sure the client sees the same `XDG_RUNTIME_DIR` |
| `daemon_state` is `CRASHED` | the runtime exited on its own; the log shows its last lines; `lazyllama service start` |
| `daemon_state` is `DEGRADED` | the runtime is unhealthy or a listener failed; see `tasks` in `lazyllama status --json` |
| GPU memory still full after stopping | `nvidia-smi --query-compute-apps=pid,used_memory --format=csv`; in managed mode this should not happen — report it with the daemon log |

**Crash dump and the runtime fingerprint.** The crash dump (Ctrl+D in the TUI, `POST /admin/crash-dump`) is a file `crash/lazyllama_crash_<timestamp>.txt` under `storage.data_dir` (default: the state directory, `$XDG_STATE_HOME/lazyllama`, else `~/.local/state/lazyllama`), readable by the owner only (file 0600, a `crash/` directory that the daemon makes 0700). A dump is always a new file: nothing is overwritten and no link is followed, and a name that is taken gets `_2`, `_3` and so on before `.txt`. After the dump text it holds a section `--- RUNTIME FINGERPRINT ---` with the fingerprint of the runtime the daemon started last (REQ-RT-006, REQ-RT-007): runtime id, repository, branch, commit, SHA-256 of `llama-server` and of the `libllama*`, `libggml*` and `libmtmd*` files next to it, compiler, build date, CUDA version and the capability set (build date and CUDA version are null until a captured `--version` shows a line for them). Each field is `{ "value": ..., "source": ... }`. A field that could not be determined has `"value": null` and the reason in `source`. Git facts come from the files of the runtime's `root/.git`, never from a `git` process; a credential in the remote URL is removed. The commit of the tree is checked against the one in `--version`, which wins where they differ (see [runtimes](runtimes.md)). Before the first start the section says `unavailable` with the reason. In external mode it is the fingerprint of the configured binary (probed for the dump if needed; `runtime_id.source` says that the unit may run another), or `unavailable` when no binary is configured.

The daemon removes its socket and token on a clean stop. After a crash a leftover socket is
detected and replaced at the next start; the lock is released by the kernel.

## Migrating a v1 config

A v1 config still loads. See [upgrade](upgrade.md#config-v1-to-v2-unreleased-after-030) for `config migrate`, and
[configuration](configuration.md) for every v2 key.
