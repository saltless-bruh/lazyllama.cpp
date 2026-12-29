# LazyLlama CLI reference

For the unreleased version after 0.3.0.

One binary, `lazyllama`. With no subcommand it opens the TUI. Every command except `daemon`,
`tui` and `config check` talks to a running daemon through its documented API: the Unix socket
`$XDG_RUNTIME_DIR/lazyllama/lazyllama.sock` first, then `http://127.0.0.1:<daemon.port>`
(`control_port` in a v1 file)
with the admin token from `$XDG_RUNTIME_DIR/lazyllama/admin.token`.

Global flags: `--json` (print JSON only), `--config <file>`, and the v0.2 overrides `--port`,
`--host`, `--service-name`. No command prompts. Output has no color or cursor codes.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | error (including a command whose feature is not built yet: "not available in this version") |
| 2 | usage or invalid config; also a destructive command without `--yes` |
| 3 | daemon unreachable — stdout says `OFFLINE`, stderr lists the endpoints tried, or names the daemon that took the connection and did not answer within the limit (10 s for a read, 120 s for an action). An action then also says that its result is unknown |
| 4 | unauthorized (for example a stale admin token) |
| 5 | the daemon refused or could not do it: every answer with a daemon error code (`MODEL_BUSY`, `ORACLE_REJECTED`, `MODEL_NOT_FOUND`, `RUNTIME_NOT_FOUND`, `CONFIG_INVALID` from the daemon, capability missing), except `INTERNAL` (exit 1) and a bad token (exit 4) |
| 6 | verification failed |

With `--json`, a failure prints `{"error": "OFFLINE" | "UNAUTHORIZED" | "REJECTED" | "USAGE" | "CONFIG_INVALID" | "ERROR", "message": "…"}`
on stdout and nothing on stderr (`config check` keeps its `{"valid": false, "error": …}` shape).

Pipes: when the reader closes stdout early (`lazyllama process list --json | head -c 200`), the
command stops quietly with exit 0. Any other write error (for example a full disk) exits 1.

## Commands

| Command | API | `--json` output |
|---|---|---|
| `lazyllama daemon [--allow-root]` | — | runs the daemon (see `docs/operations.md`) |
| `lazyllama tui` | socket/loopback + `/admin/events` | — |
| `lazyllama config check` | none (see [config check](#config-check)) | `{"valid", "path", "source", "config"}`; secrets are `"***"` |
| `lazyllama config migrate [--router-ini PATH]` | none (rewrites the config file) | `{"migrated", "backup", "router_ini_backup", "notes"}`; refusals exit 2 and write nothing |
| `lazyllama config reload` | `POST /admin/config/reload` | `{"ok", "revision", "pending_restart"}`; an invalid new config exits 2 (`{"error":"CONFIG_INVALID","message"}`) and the daemon keeps the running config |
| `lazyllama status` | `GET /v1/status` | the status object: `daemon_state`, `version`, `api_version`, `runtime{id, mode, commit, binary_hash_prefix, unknown_reason, health}` (from facts the daemon already has: the last started runtime, or in external mode the last probe of the configured binary, then with `note`; a `note` also says when the last started runtime does not run now; status never probes; `unknown_reason` says why a value is null, without host paths, and `runtime list` has the detail), `resident{profile, unit_state, since}` (`profile` and `since` are null while nothing is shown to be resident: after the runtime stopped, crashed, restarted or was switched, and after a load that failed and left the old model unloaded; `/admin/events` then sends `active_model` with `profile: null`), `telemetry{vram_used_mb, vram_total_mb, ram_used_gb, ram_total_gb, gpu_util_pct}`, `startup_residency`, `tasks[{name, state, restarts, last_error}]`, `unavailable[{id, code, reason}]` (profiles that cannot be used: `MODEL_NOT_FOUND`, `RUNTIME_NOT_FOUND`; an empty list when all are usable), plus `config{revision, pending_restart, last_error}` and the v0.2 fields. When `daemon.fallback_profile` is set and not marked stable, `fallback_warning{profile, stable: false, reason}` names it, and the text output has one `warning:` line. The text output also shows the runtime's commit, or `commit n/a` with `unknown_reason`, and one `unavailable: <id> <code>: <reason>` line for each profile in `unavailable`, or `unavailable: n/a (<unavailable_error>)` when that list could not be measured. A profile is marked stable only by the record of a completed validation workload, never by a load. `runtime validate` does not set the mark. This version cannot set it yet, so each configured fallback profile is warned about and no action is needed |
| `lazyllama model list` | `GET /v1/models` | `{"object":"list","data":[{"id",…}]}`: the profiles with `serve = true` whose runtime binary and model file (GGUF magic) are available. An unavailable profile is in `lazyllama status` under `unavailable`; a request for a profile with `serve = false` gets 404 `MODEL_NOT_FOUND` |
| `lazyllama profile list` | `GET /admin/profiles` | `[{"id","model","offload","est_vram_gb","est_ram_gb"}]`. The text output also reads `GET /v1/status` and puts an `unavailable: <code>: <reason>` line under each profile that cannot be used; `--json` prints the rows only |
| `lazyllama profile show <id>` | `GET /admin/profile/<id>` | `{"id","runtime","model","serve","description","est_vram_gb","est_ram_gb","params","extra_args","process_env","resolved":{"args","env_hash","resolved_hash","fingerprint":{"commit","server_sha256"}},"resolved_note"}`; secret-looking env values are `"<withheld>"`. `fingerprint` names the build of the runtime, each part as `{"value","source"}` (an unknown part has `null` and the reason); it is part of `resolved_hash`, so another binary under the same profile is a change: the first `profile apply` after a rebuild restarts the runtime (where the config instead names another executable, a changed model-scope value of the applied profile still reloads the model in the running process) |
| `lazyllama profile apply <id> [--force]` | `POST /admin/profile/apply` | `{"change","statement","runtime","profile","pid_before","pid_after","active_at_start","cancelled","dry_run","forced","oracle":{"ok","need_vram_gb","total_vram_gb","need_ram_gb","total_ram_gb","reserve_vram_gb","reserve_ram_gb"},"oracle_note"}` |
| `lazyllama profile derive-baseline <id> --as <new>` | `POST /admin/profile/derive-baseline` | `{"profile","derived","file","backup","reloaded","reload_error","not_expressed":[{"param","reason"}]}`; `not_expressed` lists the optimizations that could not be switched off for that runtime |
| `lazyllama runtime list` | `GET /admin/runtimes` | `{"active", "health", "runtimes":[{"id","type","server","active","available","reason","fingerprint":{"commit","commit_source","branch","branch_source","binary_sha256","binary_sha256_source","build","build_source","cuda_version","cuda_source"},"capabilities":{"<name>":{"present","variant","provenance","evidence"}}}]}`; a value that was not measured is `null` and its `_source` says why. The row of a runtime whose process is alive also has `running_build{server,binary_sha256,binary_sha256_source,commit,commit_source,differs_from_configured}`; `fingerprint` is always the configured file's. `build` is the text of the `version:` line, as `N (commit)` or `X (build N, commit C)`; any other line gives `null` |
| `lazyllama runtime use <id> [--force]` | `POST /admin/runtime/use` | as `profile apply`, without `oracle` |
| `lazyllama runtime validate <id> [--force]` | `POST /admin/runtime/validate` | `{"runtime","profile","pass","binary_sha256","record","checks":[{"id","ok","detail"}],"failure","restored","restore_error","restore_warning","note"}`; `restored` is `restored`, `not_running`, `operator_stop` or `failed`. Exit 0: passed and restored; 1: the restore failed (also when a check failed too; the output shows both); else 6: a check failed (the record is stored) |
| `lazyllama runtime promote <candidate> --to <target>` | `POST /admin/runtime/promote` | `{"candidate","target","changed","binary_sha256","record","damaged_records","file","backup","previous","env_differs","env_note","active","next","shared_note","previous_note","reloaded","reload_error"}`; `active` is `null` in external mode; when the target has the build already, `changed` is `false`, nothing is written and `backup` and `previous` are `null` |
| `lazyllama service start\|restart` | `POST /admin/runtime/{verb}` | `{"ok", "verb", "mode"}` |
| `lazyllama service stop --yes` | `POST /admin/runtime/stop` | as above |
| `lazyllama process list` | `GET /admin/processes` | `[{"pid","name","memory_bytes","gpu_memory_bytes","gpu_memory_reason","command","start_time_ticks","uid"}]` |
| `lazyllama process term <pid>` | `POST /admin/processes/<pid>/term` | `{"accepted", "result"}` |
| `lazyllama process kill <pid> --yes` | `POST /admin/processes/<pid>/kill` | as above |

## Stop mark

A stop or an emergency stop that comes between a preview (or a TUI prompt) and its change wins.

- `dry_run` answers of `runtime use`, `profile apply`, `profile/<id>/params` and
  `runtime validate` have `stop_mark`. So has `GET /admin/requests`, with `stopped` (`true` when
  the main runtime does not run and no start, switch or validation is under way). Managed mode
  only. The mark is an opaque string: it names the daemon run and the count of the stops.
- The same four routes, `POST /admin/runtime/restart` and `POST /admin/hotswap` take an optional
  `stop_mark`. When a stop came after that mark, or the daemon was restarted, the answer is HTTP
  409 `PROCESS_CHANGED`, nothing starts and nothing is written. A command exits 5. Without the
  field, there is no such check.
- The CLI sends the mark of its preview, and the TUI sends the mark of its prompt.
  `service restart` has no preview and sends none.

## config check

`config check` needs no daemon and starts none. It does run the configured `llama-server` with
`--help` and `--version` (hermetic env, bounded by a timeout), for a v2 file only, when a setting
needs them to be judged: a sampler flag in a profile's `extra_args`, or any key in a runtime's
`preset_globals`. It loads no model and opens no port. A sampler setting is refused for a router,
as a start refuses it. A runtime that cannot be probed is judged as a router.

## Admin routes of the TUI screens

These have no CLI command. All need the admin scope.

| Route | Answer |
|---|---|
| `GET /admin/tuner?profile=<id>` | `{"profile","profiles","runtime","read_only","resident","resident_reason","controls":[{"param","page","kind","step","min","max","scope","value","enabled","reason","note","choices"}]}`, and `"restarts_on_change":true` when the runtime was rebuilt since the process of the resident profile started, so that a change restarts it; an unknown ID gives the first profile; `value` is `null` when the profile does not set the param |
| `POST /admin/profile/<id>/params` with `{"params":{"<name>":value or null},"dry_run","force"}` | `{"profile","dry_run","written","applied","resident","change","statement","scope","file","backup","active_at_start","cancelled","oracle"}`; `dry_run` answers with `active` and `queued` and writes nothing; `null` removes a param. A refusal writes nothing. `scope` is `runtime_restart` on a runtime with no router. `false` for a switch that writes no flag is refused. When the file holds the values already, `written` is `false` and `backup` is `null`, and the runtime is still brought to them. An error with `details.applied = false` means the file holds the values and the runtime does not (`details.written`: whether this request wrote it) |
| `GET /admin/models` | `[{"id","runtime","model","serve","available","code","reason","oracle","oracle_note"}]` |

`service` acts on the runtime's owner: the daemon's child in managed mode (a default runtime, or `llama_server` in a v1 file),
the systemd unit in external mode. `process term|kill` send the start time and UID from the
daemon's own table; the daemon re-checks them and signals the exact PID.

Not available in this version (exit 1): `bench …`, `trace`, `tune …`.

## Validating and promoting a runtime

See [runtimes](runtimes.md). `runtime validate` needs managed mode (external mode:
`ENDPOINT_NOT_SUPPORTED`, exit 5). It states first what it will stop, as `runtime use` does, and
with `--json` that statement goes to stderr. It refuses before anything stops (exit 5):
`RUNTIME_NOT_FOUND`, `RUNTIME_CAPABILITY_MISSING`, `MODEL_NOT_FOUND`, `ORACLE_REJECTED`,
`CONFIG_INVALID` (no served profile) or `RUNTIME_START_FAILED` (the candidate cannot be probed
or hashed, or the model that the main runtime holds cannot be read). A run that gives no verdict (operator stop, the main runtime did not stop, no port)
is `RUNTIME_START_FAILED`, exit 5, and stores no record.

`runtime promote` works in both modes and restarts nothing. It refuses (exit 5) with
`VALIDATION_REQUIRED` (no matching record, a later failure or a damaged later record),
`RUNTIME_NOT_FOUND`, or `CONFIG_INVALID` (a v1 file: run `config migrate`; candidate and target
are the same; the file changed while it was promoted; the file cannot be rewritten without
changing other bytes, or without losing a comment). If the daemon cannot reload the written config,
`next` says so first and names `lazyllama config reload`. `previous_note` says when the files of
the target changed since the last promotion, so that `previous` cannot give the earlier build
back.

## Switching runtimes and applying profiles

These commands work in managed mode only. In external mode they are refused
(`ENDPOINT_NOT_SUPPORTED`, exit 5, the message says `external mode`).

`runtime list` works in both modes. In external mode it is a read-only report of the configured
binaries, probed with `--help`/`--version` on first use: `active` is `null` (at the top and per
runtime, because what the unit runs is not known), and it adds `mode: "external"`, `note` (the
fingerprint is of the configured file, not proof of what the unit runs) and
`unavailable_features: [{"feature","reason"}]`. With no runtime configured it also has
`fingerprint: null`, `capabilities: null` and `reason`. `status` lists the same features and, per
helper, `helpers.<id>` as `unavailable`. In managed mode `status` prints one `helper:` line for each
helper, with its state and, when there is one, the reason ([runtimes](runtimes.md#helpers)). The
process screen's terminate and kill refuse every process that the daemon started.
See [operations](operations.md).

Codes of `unavailable` (in `status` and `profile list`): `RUNTIME_NOT_FOUND` (the server file of the runtime cannot be used), `MODEL_NOT_FOUND` (the model file is missing or is not a GGUF file), `RUNTIME_CAPABILITY_MISSING` (the runtime cannot take a setting of the profile) and `CONFIG_INVALID` (a setting of the profile cannot be written for the runtime).

`change` is `none` (nothing to do), `reload_model` (the same process, the model is reloaded) or
`restart_process` (a new process: another runtime, another effective env, a process-scope
setting, or a runtime without a router). The text form first prints what will happen and the
number of active and queued requests, then does it. With `--json` that statement goes to stderr
and stdout holds only the final object. Every refusal exits 5; with `--json` it prints
`{"error","message"}`.

Both `runtime use` and `profile apply` wait, with no time limit, until no request of the main
runtime is streaming. New requests queue meanwhile. Ctrl-C gives up: nothing has changed.
`--force` cancels the active streams instead. A cancelled client gets a broken stream, never a
normal end. Once the streams are over, the change finishes even if the CLI goes away.

A client's request (`/v1/ensure`, `/v1/ensure/stream` or an inference request) restarts the
runtime by the same path when its profile has another env than the running process (another
`env` or `process_env`). It waits for the active streams in the same way and never cuts them.
While it waits, later requests queue behind it. `service stop` cancels it. A request never changes
the runtime: a profile of another runtime is refused with `MODEL_NOT_FOUND`, and the message
names the `profile apply` command. With the `router_ini` of a v1 file, or in external mode, no request
restarts anything.

A target that cannot run its profiles is refused before anything is stopped (exit 5), and the
running process stays. The target is checked again after the wait, so a config reload during the
wait counts. `service stop`, Ctrl+K and `service restart` cancel a waiting switch. `profile apply` also refuses a profile
that the memory oracle says does not fit (`ORACLE_REJECTED`); `--force` does not override that.

A model reload makes the router read its preset again (`GET /models?reload=1`), checks that the
router's model list shows the new values, loads the model and waits until it is ready. If the
router does not show them, the command fails. The daemon then writes the old preset again and has
the router read it. The message says if the router holds the old preset again. If not, nothing
counts as applied and the next apply reloads the model. The model may be unloaded. Run
`lazyllama service restart` then. A load that fails or does not end in time is also an error.

With a v1 file that sets `router_ini`, your INI holds the model settings, so `profile apply` is
refused (`CONFIG_INVALID`). Remove `router_ini` with `lazyllama config migrate`. `runtime use` still works.

`profile derive-baseline` needs a v2 config. It adds `[profiles.<new>]` at the end of the
config file, with every optimization off, after a numbered backup, and reloads the config. An
ID in use (ignoring case) and a profile with a literal secret in `process_env` are refused.
It removes the profile's `extra_args` and `LLAMA_ARG_*` variables that turn an optimization on,
with their values: speculation and draft options (`--spec-type`, `--spec-default`, a draft model,
a preset that brings one), the MoE cache and the default-on async split. Other arguments stay.
An option's documented off value (`spec-type = none`, `moe-cache-slots = 0`) turns nothing on.
`not_expressed` names, without its value, each optimization that the runtime's `env` sets and, in
router mode, each such key of its `preset_globals`, unless the new profile writes that option
itself. It also names a switch in `extra_args` that has a value after it, which stays. The
runtime table is not changed: remove the entry there.
It works in both modes. In external mode the off switches follow the capabilities of the
configured binary, which may not be what the unit runs; if that binary cannot be probed, the
command exits 5 with the probe's reason and writes nothing.

## Helpers

`lazyllama status` lists each helper with its state. No command sends them a request: a client
posts to `/v1/embeddings` or `/v1/rerank` on the daemon ([helper routes](runtimes.md#helper-routes)):

```bash
curl -H 'Authorization: Bearer <key>' -H 'Content-Type: application/json' \
  http://127.0.0.1:8765/v1/embeddings -d '{"model":"<helper-id>","input":"text"}'
curl -H 'Authorization: Bearer <key>' -H 'Content-Type: application/json' \
  http://127.0.0.1:8765/v1/rerank -d '{"model":"<helper-id>","query":"q","documents":["a"]}'
```

## config migrate

`lazyllama [--config FILE] config migrate [--router-ini PATH]` converts a v1 config to schema v2
in place. Every section of the router INI (`--router-ini`, else the config's `router_ini`)
becomes `[profiles.<section>]`: keys the parameter registry knows become typed params, other
keys go to `extra_args`, and `[*]` becomes `[runtimes.default.preset_globals]`. A sampler key
(`temp`, `top-p`, ...) is dropped with a note. A note also names each `[*]` key that the help of
`llama_server` does not list: that key stays, and the daemon refuses to start with it. The v1
`[profiles.X]` entry with the same ID supplies `est_vram_gb`/`est_ram_gb`. The old file is copied
to `config.toml.v1.bak` (then `.v1.bak.1`, …), the INI is copied beside it, and the new file is
written atomically with the old file's mode. The INI itself is only read. Keys v2 has no place for
(`default_ngl`, `default_ctx`, `router_base`, `offload`) are listed as notes. It refuses, and
writes nothing, for a literal `infer_bearer` or `control_token` (remove `infer_bearer`, or set
`control_token_env`; see [upgrade](upgrade.md#config-v1-to-v2-unreleased-after-030)), a non-loopback `host`, an INI
line it cannot map exactly, router sections that differ only by case, and a v1 file with sections
but no `llama_server`.
