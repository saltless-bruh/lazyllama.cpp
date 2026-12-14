# LazyLlama CLI reference (v0.3)

One binary, `lazyllama`. With no subcommand it opens the TUI. Every command except `daemon`,
`tui` and `config check` talks to a running daemon through its documented API: the Unix socket
`$XDG_RUNTIME_DIR/lazyllama/lazyllama.sock` first, then `http://127.0.0.1:<control_port>`
with the admin token from `$XDG_RUNTIME_DIR/lazyllama/admin.token`.

Global flags: `--json` (print JSON only), `--config <file>`, and the v0.2 overrides `--port`,
`--host`, `--service-name`. No command prompts. Output has no color or cursor codes.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | error (including a command whose feature is not built yet: "not available in this version") |
| 2 | usage or invalid config; also a destructive command without `--yes` |
| 3 | daemon unreachable — stdout says `OFFLINE`, stderr lists the endpoints tried |
| 4 | unauthorized (for example a stale admin token) |
| 5 | rejected (`MODEL_BUSY`, `ORACLE_REJECTED`, capability missing) |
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
| `lazyllama config check` | none (starts nothing) | `{"valid", "path", "source", "config"}`; secrets are `"***"` |
| `lazyllama config migrate [--router-ini PATH]` | none (rewrites the config file) | `{"migrated", "backup", "router_ini_backup", "notes"}`; refusals exit 2 and write nothing |
| `lazyllama config reload` | `POST /admin/config/reload` | `{"ok", "revision", "pending_restart"}`; an invalid new config exits 2 (`{"error":"CONFIG_INVALID","message"}`) and the daemon keeps the running config |
| `lazyllama status` | `GET /v1/status` | the status object: `daemon_state`, `version`, `api_version`, `runtime{id, mode, commit, binary_hash_prefix, unknown_reason, health}`, `resident{profile, unit_state, since}`, `telemetry{vram_used_mb, vram_total_mb, ram_used_gb, ram_total_gb, gpu_util_pct}`, `startup_residency`, `tasks[{name, state, restarts, last_error}]`, `unavailable[{id, code, reason}]` (profiles that cannot be used: `MODEL_NOT_FOUND`, `RUNTIME_NOT_FOUND`; an empty list when all are usable), plus `config{revision, pending_restart, last_error}` and the v0.2 fields |
| `lazyllama model list` | `GET /v1/models` | `{"object":"list","data":[{"id",…}]}`: the profiles with `serve = true` whose runtime binary and model file (GGUF magic) are available. An unavailable profile is in `lazyllama status` under `unavailable`; a request for a profile with `serve = false` gets 404 `MODEL_NOT_FOUND` |
| `lazyllama profile list` | `GET /admin/profiles` | `[{"id","model","offload","est_vram_gb","est_ram_gb"}]` |
| `lazyllama service start\|restart` | `POST /admin/runtime/{verb}` | `{"ok", "verb", "mode"}` |
| `lazyllama service stop --yes` | `POST /admin/runtime/stop` | as above |
| `lazyllama process list` | `GET /admin/processes` | `[{"pid","name","memory_bytes","gpu_memory_bytes","gpu_memory_reason","command","start_time_ticks","uid"}]` |
| `lazyllama process term <pid>` | `POST /admin/processes/<pid>/term` | `{"accepted", "result"}` |
| `lazyllama process kill <pid> --yes` | `POST /admin/processes/<pid>/kill` | as above |

`service` acts on the runtime's owner: the daemon's child in managed mode (`llama_server` set),
the systemd unit in external mode. `process term|kill` send the start time and UID from the
daemon's own table; the daemon re-checks them and signals the exact PID.

Not available in this version (exit 1): `runtime …`, `bench …`, `trace`, `tune …`,
`profile show|apply|derive-baseline`.

## config migrate

`lazyllama [--config FILE] config migrate [--router-ini PATH]` converts a v1 config to schema v2
in place. Every section of the router INI (`--router-ini`, else the config's `router_ini`)
becomes `[profiles.<section>]`: keys the parameter registry knows become typed params, other
keys go to `extra_args`, and `[*]` becomes `[runtimes.default.preset_globals]`. The v1
`[profiles.X]` entry with the same ID supplies `est_vram_gb`/`est_ram_gb`. The old file is copied
to `config.toml.v1.bak` (then `.v1.bak.1`, …), the INI is copied beside it, and the new file is
written atomically with the old file's mode. The INI itself is only read. Keys v2 has no place for
(`default_ngl`, `default_ctx`, `router_base`, `offload`) are listed as notes. It refuses, and
writes nothing, for a literal `infer_bearer` or `control_token` (set `upstream.api_key_env` or
`control_token_env`), a non-loopback `host`, an INI line it cannot map exactly, router sections
that differ only by case, and a v1 file with sections but no `llama_server`.
