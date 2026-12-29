# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow SemVer.

## [Unreleased]

### Changed
- **A literal secret in a runtime, profile or helper table makes a v2 config invalid**
  (`extra_args`, `env`, `process_env`, `preset_globals`). Name a file instead. `config check`
  hides such values, and they are taken out of runtime output.

### Fixed
- The resolved profile, `profile show` and the validation record name the build of the runtime
  (commit and binary hash), and it is part of `resolved_hash`. When only the build differs from
  the running process, `profile apply` restarts the runtime.
- A model load whose worker process ended, while the router still lists the model as loading, is
  unloaded and reported after about one second, not after `model_load_ms` (managed mode and
  `runtime validate`). A runtime without `--no-models-autoload` loads by the first request and has
  no such watch.
- `config.pending_restart` no longer lists a profile key that the running process already holds,
  for example after `profile apply`, a tuner apply or a restart. It lists a profile again when the
  process holds another value than the config.
- The Qwen example profiles carry `est_vram_gb` and `est_ram_gb`, measured on the reference host.
  Without them the oracle refused all three with `ORACLE_REJECTED`.
- The daemon answers sooner after its start: the scan of the host before it listens no longer
  reads every process.
- An unknown key of a profile no longer shows its value, and an unreadable line of the router INI
  is named by its number. A plural credential name (`api-tokens`, `API_KEYS`) with a text value
  is a literal secret.
- The first `profile apply` after a rebuild of the runtime restarts it, also when nothing was
  applied before, and records the new build.
- After such a rebuild, the TUI tuner asks to "restart the runtime", not to "reload the model".
- With no router, `profile apply` of the profile that already runs unchanged no longer restarts
  the process: it answers "nothing changes".
- A config diagnostic no longer repeats a value that can be a secret (by its place or its
  form): it gives the type. Such a message could show a secret in the log and in `/v1/status`.
  An error of meaning (a range, a reference, a profile param) now names its line and column.
- A credential word at the end of a name part counts too (`TS_AUTHKEY`, `OPENAIKEY`,
  `API_KEY2`). `config check` printed again a mistyped flag that held its value. The writer of a
  derived profile now judges a name as the loader does.
- A number as the value of a credential option or variable is a literal secret too.
- More forms of a literal secret are refused: a proxy `user:password@host`, `AUTHORIZATION`, a
  preset key with white space, and a URL with a user part or a `token=` or `key=` query value.
  `config check` hides the value after an `extra_args` flag that it cannot confirm.
- A migration that is refused for a secret in the router INI names that file, the section and the
  key. `TIKTOKEN_CACHE_DIR` and `SSLKEYLOGFILE` are no longer refused as secrets. A flag that
  LazyLlama cannot confirm is named by its place only, and the place of a refused `extra_args`
  entry is its own.
- A `LLAMA_ARG_*` env variable that the help names for an option is judged like the flag of that
  option. Before this change, a value that the help does not list reached the runtime.
- A stop or an emergency stop while `runtime use`, `profile apply` or `runtime validate` showed
  its preview, or while the TUI asked you to confirm a change, was undone by the change. The
  admin API has a new optional field `stop_mark` (CR-24).
- A mistyped flag that holds its value (`--hf-token:VALUE`, a quoted `"--api-key" VALUE`) was
  repeated in status, the log, errors and `profile show`. A refused entry is now named by its
  flag only when the help lists it, else by its place.
- The generated router presets, their `.bak`, the validation scratch directory and the console
  history were readable by other users. They can hold a credential: the files are now 0600 and
  the directories 0700, also for files that are already there, from their next write.
- A credential in an `extra_args` entry with white space, or a value with no flag before it,
  could be shown in status, the log, `profile show` and `config check`. A log line could keep
  the end of a credential that another one begins.
- A stop or an emergency stop while the daemon still probed its runtime at start-up was
  ignored, and the runtime started afterwards. A router runtime is again probed once there.
- On a runtime with no router, a request for another profile was answered by the model that
  the process held, under the requested name. The request now restarts the runtime with that
  profile, and the hot-swap no longer reports a model that the process does not hold.
- A crash dump never overwrites a file or follows a symbolic link: a taken name gets a number.
- `runtime validate` logs the `LLAMA_ARG_*` warning for the candidate's start too.
- A capability override no longer switches off the check of a typed param's value against the
  list in the runtime's help. It allows only what it names.
- A credential under a short spelling (`-hft` is `--hf-token`, and any spelling that the
  runtime's help gives) is hidden in validation records, `profile show`, `config check` and the
  runtime's log lines. A flag and value written as one entry is refused without its text.
- A default runtime with no router now starts: with `daemon.preload_profile` at daemon start,
  else with the first request for one of its served profiles. `service start` and
  `runtime use` take `preload_profile` or the only served profile. Before, it did not start and
  the daemon was `DEGRADED`.

### Added
- The text output of `lazyllama status` shows the runtime's commit (or `commit n/a` with the
  reason) and each profile that cannot be used, with its code and reason. `profile list` shows
  the same under the profile.
- Config schema v2 (`schema_version = 2`): `[daemon]`, `[security]` with labeled
  `[[security.keys]]`, `[storage]`, `[upstream]`, `[oracle]`, `[runtimes.<id>]` and typed
  `[profiles.<id>]`. `security.require_auth` is `true` by default. A v1 file still loads;
  `lazyllama config migrate` converts it and writes `require_auth = false`. See
  `docs/configuration.md` and `docs/upgrade.md`.
- A probe of each runtime binary for its capabilities and fingerprint (commit, binary hash,
  build). A setting that the runtime does not support is refused. The healthy running runtime
  is also asked for `GET /models` and `GET /metrics`, and `lazyllama runtime list` shows the
  result with provenance `probe:api`.
- `lazyllama runtime list` and `runtime use <id>`: see the configured runtimes and switch
  between them. The switch waits for the active streams unless `--force` is given.
- `lazyllama profile show <id>` and `profile apply <id>`: resolve a profile and apply it, with
  the decision of the memory oracle. It reloads the model, or restarts the runtime when the
  runtime or its env differs.
- `lazyllama runtime validate <id>` and `runtime promote <candidate> --to <target>`: check a
  new build in a scratch run, and move it into another runtime only when that check passed for
  the same binary.
- The capabilities of the Codacus `perf` build (T4.13, REQ-RT-015, REQ-MOE-011): `moe_cache`
  (slots), `moe_cache_profile`, `mtp`, `async_cpu_split` (on by default) and `turboquant_kv` are
  read from `--help`. A profile can set `moe_cache_capacity` on such a build, and
  `profile derive-baseline` writes `--no-sched-async-cpu` there. A `turbo*` KV type, of the
  model or the draft, from a param, `extra_args`, `preset_globals` or a `LLAMA_ARG_*` variable,
  is refused on a runtime without `turboquant_kv`. `runtime list` adds `build_source`.
- Helper instances (T4.18, REQ-RT-023, REQ-CFG-014): in managed mode the daemon runs each
  `[helpers.<id>]` as its own guarded `llama-server` on the CPU, with its own key, restarts it
  with back-off, and reports it in `/v1/status.helpers` and `lazyllama status`.
- A warning in `/v1/status.fallback_warning` and `lazyllama status` while
  `daemon.fallback_profile` is not marked stable (T4.1, REQ-PROF-008). Only a validation
  workload record marks a profile stable, and no version makes one yet.
- Helper routes (T4.19, REQ-PRX-021): `POST /v1/embeddings` and `POST /v1/rerank` forward a
  request byte for byte to the helper that `model` names, also while a model loads or the main
  runtime is down.

### Fixed
- A `LLAMA_ARG_*` variable that the runtime's help does not list was passed on without a word.
  Each start now logs a warning that names it.
- A value that the runtime's help does not list for an option (`cache_type_k = "x"`) was
  passed on. It is now refused before anything starts, with the list in the error.
- A flag in `extra_args` after a credential flag without a value (`--hf-token --x`) reached a
  router unchecked. A start and `config check` now refuse it.
- A request for a profile with another env (`env`, `process_env`) now restarts the runtime for
  it, after the active streams have ended. A request for a profile of another runtime is refused
  with `MODEL_NOT_FOUND` and names `lazyllama profile apply`.
- A sampler key in `router.ini` (`temp`, `top-p`, ...) no longer stops the runtime after
  `config migrate`: the migration drops it with a note, a v1 file in memory keeps serving the
  profile, and `config check` refuses a sampler flag of a profile on a router runtime.
- `config check` refuses a sampler key in `preset_globals` of a v2 file, as a start does.
- A config reload while a request waited to switch the env group could make that request change
  the runtime. It is refused now.
- The API probe no longer logs `metrics no` for a router that answers `GET /metrics` with 400;
  it logs `metrics unknown` with the reason.
- A `preset_globals` key that the runtime's help does not list, or a sampler key, no longer
  reaches the router: the start is refused and names the key. `config migrate` reports such
  keys of `[*]`.
- GPU values are no longer all `n/a` with a driver that prints the temperature with decimals
  (seen with 620.85): the temperature is rounded to a whole degree.
- `status.resident` no longer names a model that nothing holds: it is null after the runtime
  stops, crashes, restarts or is switched, and after a failed load that unloaded the old model.
  A runtime with no router shows its profile from the first healthy probe. The `active_model`
  event of `/admin/events` can now carry `profile: null`.
- The TCP listener holds at most 256 open connections, and closes a connection whose request head
  does not arrive within 10 s (of the open, or of the first byte of a later request), and a
  kept-alive connection with no next request after 120 s. Before, a local process without a key
  could use every file descriptor. The listener now speaks HTTP/1 only (HTTP/2 without TLS is no
  longer answered). The Unix socket is not limited.
- The daemon holds at most 256 MiB of request bodies at once, all requests together; above that a
  chat, embeddings or rerank request gets 503 `MODEL_BUSY` with `Retry-After`. Before, a client
  with a key could use all memory with requests that waited for a model load.
- A client that takes no data of an answer for 300 s is disconnected (on TCP; the Unix socket has
  no such timer on its connections), and a request that still streams frees its slot and its
  upstream connection. Before, the next change without `--force` waited
  for it without end and held back all model requests.
- A request body that sends no data for 30 s is ended with 400 `REQUEST_INVALID` and its
  connection closes, on TCP and on the Unix socket. Before, stalled uploads could hold the whole
  body budget and every other request got 503.
- A chat, embeddings or rerank request body that cannot be read (for example a malformed chunk)
  gets 400 `REQUEST_INVALID` with the reason. Before, it got 413 "exceeds max_body_bytes".
- CI refuses an `unsafe` block without a `SAFETY:` comment.
- Router presets and the promotion note are written off the daemon's async workers, so a slow
  disk does not stall proxied streams. A change that is stopped still waits for its write before
  it releases its locks.
- A daemon that stopped while it probed a helper's runtime could leave that probe's processes
  running. The stop now waits for the probe to be given up, and ending a probe kills its whole
  process group.
- A secret file is opened once, and the file that is read is the one whose owner and mode were
  checked.
- A wrongly typed value of a secret-named key in any case (`HF_TOKEN`, `DB_PASSWORD`) is no
  longer printed in the config diagnostic.
- The port audit shows `SECURE` only when every socket that listens on the runtime's port
  belongs to the daemon's own runtime, or to a process named `llama-server` or like the file of a
  configured `runtimes.<id>.server` (the first 15 bytes of the name). Before, the text
  `llama-server` anywhere in the `ss` output was enough. A failed `ss` shows `AUDIT ERROR`.
- `est_vram_gb` and `est_ram_gb` that are NaN, infinite or negative are a config error with the
  file, line and column. Before, they could turn the load gate off.
- A crash dump that could not be written is reported as an error, not as saved.
- The TUI no longer panics on the first edit of the console's placeholder text.
- A request whose `model` is not a string no longer builds that value in memory before it is
  refused.
- A config reload could let one request pass without a credential: the key table and
  `require_auth` are now one value. The record of authentication failures forgets a peer after
  one second instead of keeping every address.
- The runtime's own output could replace the process group that the daemon kills when its guard
  is killed; a printed `1` would have signaled every process of the user. The guard now reports
  the group on a stream that the runtime does not hold.
- A runtime start whose caller gave up could leave its guard and runtime running, untracked,
  until the daemon ended. That guard is now ended.
- A client that closed its connection during a model load released the load lock while the
  router still loaded, so a second load or a runtime switch could start beside it. The load now
  keeps the lock until it ends, or, in managed mode, until the runtime is stopped or goes down.
- A request whose client left while it waited for the load lock, on `GET /v1/ensure/stream`,
  still loaded its model later. It now leaves the queue.
- An admin client that disconnected (Ctrl-C, a TUI quit, a client time limit) could leave a
  runtime stopped in the middle of a restart, skip an emergency stop, release the config lock
  during a promotion or a `derive-baseline`, or leave the status on the previous model after a
  switch. These changes now run to their end, and a daemon that is stopping waits for them and
  starts no runtime. The wait for streams to end before a switch is still cancelled by a
  disconnect, except for an apply from the tuner.
- A process that took the runtime's port could be taken for the runtime and be sent the upstream
  key: between the start's port check and the runtime's bind, or after a stop. The daemon now
  shows that the listener is in the runtime's own process tree before the runtime counts as
  healthy, and sends the key only then. Managed mode therefore needs `ss`.
- A profile switch or a TUI hot-swap that waited for a model load kept polling the runtime's
  port with the upstream key after the runtime had crashed. Every such wait now ends when the
  runtime crashes, is stopped or is replaced. While the runtime lives but is not shown to be
  healthy, nothing is sent to it and the wait goes on, up to the load's time limit.
- A `service stop` or an emergency stop that came while a restart was still ending the old
  runtime could be undone: the restart then started a new one. The later stop now wins, and the
  restart says that it was cancelled.
- The runtime's ownership of its port was judged only when `/health` succeeded, and a lookup
  that could not tell left a healthy runtime in use. It is now judged on every probe: another
  listener ends the runtime, and two lookups in a row that cannot tell stop all requests to it.
  An `ss` failure is now logged.
- The late report of a runtime that had exited, or of one that had lost its port, could mark
  the runtime that had already taken its place as down.
- A runtime that crashed while its health or port was being looked up could be marked up again
  by that late result, and the key was then sent to a port that anybody could take.
- A model change or a tuner apply that came while the runtime was still starting now waits for
  it, and is not refused.
- A request over the size limit could get a broken pipe or a reset connection instead of its 413.
  The daemon now reads the rest of a refused body, up to 128 MiB and 10 s, stores none of it and
  then answers.
- `profile derive-baseline` kept a `LLAMA_ARG_*` variable of the profile that turns an
  optimization on. It now removes it, and lists one that the runtime's `env` sets in
  `not_expressed`.
- The "result is unknown" message named `lazyllama status` for changes that it does not show. It
  now says where to see a parameter change, a validation, a hot-swap and a crash dump.
- A client's `X-Api-Key` header reached the router and the helpers. The proxy now drops it with
  the other credentials. The log line of a helper request that is refused with 503 names the
  helper.
- `profile derive-baseline` kept the optimizations of a profile's `extra_args` with no message,
  and a `spec-default` global turned speculation on unseen. It now drops the former and lists the
  latter. A global or variable with the documented off value is no longer listed.
- A key of the runtime's `preset_globals` that turns an optimization on reached a derived
  baseline with no message. `not_expressed` now lists it, and the draft repository variable.
- The `version:` line of the Codacus build was not read, so its commit was never compared with
  the git tree. A list of values that runs over several lines of `--help` was cut after its
  first line.
- `config.pending_restart` dropped a changed `preset_globals` key after a reload of a profile
  that sets the key itself, although the listing could not show that the router had read the new
  preset (REQ-CFG-011/AC3).
- The process screen's terminate and kill did not protect the runtime that the daemon itself
  starts in managed mode. They now refuse every process of the daemon's own tree (REQ-PROC-005).
- The process screen refuses a helper's processes with a text that names the helper (it said
  Ctrl+K, which does not stop a helper). A helper is `ready` only when its own process answers on
  its port, gets no visibility variable of any GPU backend and `--device none` where the build
  offers it (a build without it can still use a non-CUDA GPU for single operations), and is
  killed if it does not stop. When the listener cannot be proven to be its own, the reason
  says why (`ss` missing, failed or too slow, or another process).
  A changed runtime table that a running helper holds is listed as pending.
- A helper takes from a runtime's `env`, of the variables that the help names, only those that
  tune it on the CPU or its log format: no tensor placement, draft model or multimodal
  projector reaches it. Other names pass, except `AIP_*` (it can move the listener) and the log
  file variables, which would make the helper write over the main runtime's log.
- The CLI and the TUI read a daemon answer that was cut off as an empty list or as done. It is
  now an error, and a lost answer to an action says that the result is unknown and names the
  command that shows the state.
- A daemon that accepts a connection and does not answer in time is no longer reported as
  `OFFLINE: no daemon`: the message says that it did not answer within the limit (exit 3).
- A reload listed only a helper's `port` and `model` as pending. It now lists each changed helper
  key (REQ-CFG-011/AC3).
- The API capability probe of a runtime went through an `HTTP_PROXY` or `ALL_PROXY` of the
  environment. It now asks the runtime directly (REQ-RT-003).
- `config.pending_restart` follows `preset_globals` that the router took with a reread preset,
  and lists no `runtimes.*` setting in external mode, where the status reads the new values at
  once (REQ-CFG-011/AC3).
- `runtime use <active runtime>` could say that nothing changes when the process had just ended.
  It now states and does a start (REQ-RT-010).
- `config.pending_restart` now lists the `preset_globals` and `capability_overrides` of the
  runtime that runs, also after `runtime use`, and no new runtime in external mode, where a reload
  adds it (REQ-CFG-011/AC3).
- The TUI's hot-swap and interrogator requests, with their keys, went to an `HTTP_PROXY` or
  `ALL_PROXY` of the environment. They now go to the target directly (REQ-SEC-012).
- The `config migrate` refusal for a missing `llama_server` names both ways: with
  `runtime_process_mode = "external"` the install stays external, else it changes to managed mode.
- `config.pending_restart` listed settings that a reload applies at once
  (`daemon.fallback_profile`, a profile's `est_vram_gb`, `est_ram_gb`, `description`, `tags`),
  and did not list a new `[runtimes.<id>]`, which needs a daemon restart. `profile list` now
  shows the reloaded config (REQ-CFG-011/AC3).
- `runtime use <active runtime>` said that nothing changes after a reload that changed the env,
  the preset or the command line of that runtime. It now restarts the runtime, and states that
  first. A process that already holds what the config gives stays as it is (REQ-RT-010).
- `upstream.api_key_env` and `upstream.api_key_file` were parsed and then read by nothing. In
  external mode the daemon now reads the one that is set and sends it on every router call. The
  `config migrate` hint for `infer_bearer` is now a procedure that works (REQ-SEC-003).

### Documentation
- v0.4 docs and examples (T4.17, REQ-DOC-002, -004, REQ-PROF-004): `docs/configuration.md` lists
  every v2 key (a test compares it with the schema and the parameter registry);
  `docs/runtimes.md` adds capabilities, switching and helpers; `docs/upgrade.md` covers v1 to v2.
  `examples/profiles/` holds `qwen36-safe`, `qwen36-agent` and `qwen36-long` as untested data.

### Changed
- The crash dump (Ctrl+D) is written to `crash/lazyllama_crash_<time>.txt` under
  `storage.data_dir` (default: the state directory), no longer to `$HOME`. Only the owner can
  read it.
- Tuner rework and new screens (T4.15, REQ-TUI-003, -004, REQ-CFG-012, REQ-PROF-006). `F2`
  Runtime, `F3` Models and `F4` Tuner are new; `t` opens the tuner screen (it was a popup).
  Tuner keys: `Tab`, `Up`, `Down`, `Left`, `Right`, `Enter`, `t`, `Esc` as before, and new
  `Del` (default), `b` (derive baseline), `p` (next profile), `r` (refresh), `PgUp`/`PgDn`
  (messages); the help screen lists them. Each control and the confirmation say whether an
  apply reloads the model or restarts the runtime. A switch whose `false` writes no flag
  cannot be set to `false`; where the runtime may have it on by default the control says that
  the tuner cannot turn it off. The tuner edits
  profile TOML through `POST /admin/profile/<id>/params`. **Breaking:** `/admin/tuner/apply` is
  removed and nothing writes `router.ini` (BD-06, BD-25); the tuner is read-only on a v1 config,
  in external mode and with an operator `router_ini`. The `defrag-thold`, `metrics` and API Key
  controls are gone; the hot-swap's warm-up call always sends `infer_bearer` to a loopback
  router. New `GET /admin/tuner`, `GET /admin/models`; `/admin/runtimes` adds `health` and the
  CUDA version; derive-baseline adds `not_expressed`.
- Project renamed **Saltnitor → LazyLlama** (repo `lazyllama.cpp`, command `lazyllama`; CR-15,
  T4.20). Config, runtime and state paths, unit names, env var names in examples, the log target
  and `/v1/models` `owned_by` use the new name. See `docs/upgrade.md`.

### Added
- Config migration v1 to v2 (T4.6, REQ-CFG-010, -012/AC1, REQ-MIG-007/AC7): `lazyllama config
  migrate [--router-ini PATH]` turns each router INI section into a profile (registry keys become
  typed params, other keys `extra_args`, `[*]` becomes `[runtimes.<id>].preset_globals`), keeps a
  numbered backup of the config and a copy of the INI, and writes atomically. The preset generated
  from the migrated file equals the INI. A v1 file is converted in memory with the same mapping
  and writes nothing; its literal secrets still load with a warning, but `config migrate` refuses
  them. A non-loopback `host` and router sections that differ only by case are `CONFIG_INVALID`.
- Preset generation and router hardening (T4.5, REQ-RT-018, -022, -009; fixes BD-32). With no
  `router_ini` in the config the daemon writes the router preset from the TOML profiles to
  `$XDG_STATE_HOME/lazyllama/presets/<runtime>-<env hash>.ini` (sorted, atomic, one `.bak`); a
  `router_ini` you set is passed on as before and never written. The router starts with
  `--models-max 1` and, when the runtime's `--help` lists it, `--no-models-autoload`, so a request
  never loads a model (the ensure path then loads through `POST /models/load`). A runtime with no
  router runs one model with `--alias <profile id>`. A model the daemon did not load is logged
  as an anomaly on a health tick, sets DEGRADED and is unloaded through the router; the proxy
  `ensure`, the preload and the hot-swap record their loads so they are never foreign. The resident
  check now reads `status.value` (BD-32). Preset sections carry `extra_args`.
- Runtime backend and main instance (T4.4, REQ-RT-001, -020, -021): the runtime is driven through a
  `Backend` trait; the main instance is a resident unit (runtime, env hash, profile) and a start
  with another unit replaces the tree. The runtime now starts with a hermetic environment: only
  `PATH HOME LANG LC_* TZ` from the daemon, then the runtime `env`, then the profile `process_env`.
  Ambient `LLAMA_ARG_*`, `GGML_*`, `MOE_*` are dropped with one warning. **Behavior change:** a
  variable set only in the daemon environment (for example `CUDA_VISIBLE_DEVICES`) no longer
  reaches the runtime; put it in `[runtimes.<id>.env]`.
- Parameter registry (T4.3, REQ-PROF-002): one table for every typed profile param (Appendix D) and
  `derive_baseline`. v2 profiles now reject unknown param names and wrong value types with
  `CONFIG_INVALID` naming `profiles.<id>.<key>`.
- Old-name fallback until v1.0 (REQ-MIG-008): the old config location and `SALTNITOR_*` secret
  variables are still read, with a deprecation warning; the old console history is read only.

## [0.3.0] — 2026-12-10

### Added
- Structured daemon logs (T3.11): `tracing` with levels on stdout (journald-friendly, no
  timestamps under journald, no color off a terminal); `RUST_LOG` filters them (default
  `saltnitor=info`).
- Daemon lifecycle (T3.8): one daemon per user — a second one exits 1 naming the running PID
  and socket (`flock` on `$XDG_RUNTIME_DIR/saltnitor/daemon.lock`). SIGTERM/SIGINT stop
  accepting, let in-flight requests finish for up to 30 s, stop the managed runtime and remove
  the socket and token; attached TUIs are let go at once. New v1 key `preload_profile`: the
  daemon loads that profile at startup; `/v1/status` `startup_residency` says
  `preloaded`, `preload_failed` (with `startup_residency_reason`) or `on_first_request`.
- CLI commands (T3.7): `status`, `model list`, `profile list`, `service start|stop|restart`,
  `process list|term|kill`, each with `--json`; `service stop` and `process kill` need `--yes`.
  A missing daemon prints `OFFLINE` and exits 3; a bad admin token exits 4. Reference:
  `docs/cli.md`.
- TUI as a daemon client (T3.6): `saltnitor` / `saltnitor tui` connect to the daemon (socket,
  then loopback) and never serve or start anything; quitting the TUI leaves the daemon, the
  runtime and in-flight requests running. With no daemon it shows an OFFLINE screen listing
  the endpoints it tried and retries every second. New keys: **F1** Overview (the dashboard),
  **F6** Processes, **F7** Logs (listed in the help screen). Ctrl+K is now the daemon's
  emergency stop and reports VRAM before and after.

### Changed
- There is no all-in-one mode any more: run `saltnitor daemon` (or the user unit) first.

### Fixed
- G3-fix-1: after a daemon crash the runtime guard no longer waits the 5 s stop grace when
  the daemon dies while its signal is in flight; the runtime tree ends within 2 s.
- G3-fix-1: both example units set `KillMode=mixed`, so `systemctl stop` lets the daemon
  drain streams instead of killing llama-server at once. Copy the unit again if installed.
- G3-fix-1: the CLI no longer panics when its output pipe closes early (`| head`) or the
  disk is full; with `--json` every failure is one JSON object on stdout, nothing on stderr.
- G3-fix-1: `saltnitor status` rounds VRAM to MiB and RAM to one decimal.
- Phase 3 review fixes: the per-start upstream key is passed as a 0600 file, never on a command
  line; the runtime's process group is killed even if its guard process is killed; a request to
  a stopped or crashed runtime fails at once instead of waiting 5 minutes; a stopped runtime
  makes the daemon DEGRADED; a failed start after a crash ends in CRASHED, not STARTING; a load
  after an OOM leads back to READY; a client leaving mid-load no longer leaves MODEL_LOADING;
  runtime restarts keep working after the binary is replaced; a daemon that accepts but never
  answers is reported OFFLINE; local calls ignore HTTP(S)_PROXY; a failed tuner restart is
  reported.
- The proxy now sends the router's API key when it reads `/v1/models`, so a keyed router's
  resident models are seen and requests are not re-loaded one by one.
- Managed runtime (T3.5): new config keys `llama_server = "<path>"` and
  `runtime_process_mode = "managed" | "external"`. With `llama_server` set, the daemon starts
  `llama-server --models-preset <router_ini> --models-max 1 --host 127.0.0.1 --port <port>
  --api-key-file <0600 file with a random per-start key>` under a `runtime-guard` process that ends the whole process tree
  (router and per-model workers) within 2 s when the daemon dies, even by SIGKILL. Without it,
  external mode keeps systemd in charge, as before. The runtime's output goes to the daemon log;
  `/v1/status` shows its health. A busy runtime port fails the start with `RUNTIME_START_FAILED`
  naming the PID that holds it. `POST /admin/runtime/{start,stop,restart,emergency-stop}`; the
  emergency stop reports VRAM before and after.
- Daemon admin API (T3.3): `/admin/*` on a Unix socket at `$XDG_RUNTIME_DIR/saltnitor/saltnitor.sock`
  (dir 0700, socket 0600, peer UID must match) and on the loopback listener with a per-start
  admin token in `$XDG_RUNTIME_DIR/saltnitor/admin.token` (0600). Inference keys get 403 there;
  the admin token also works on `/v1/*`. The daemon refuses to start without `XDG_RUNTIME_DIR`
  and refuses root unless `--allow-root`. Routes so far: `GET /admin/session`, `GET /admin/profiles`.
- Headless daemon (T3.2): `saltnitor daemon` serves `/healthz` and `/v1/*` without a terminal;
  `/v1/status` adds `daemon_state`, `version`, `api_version`, `runtime`, `resident`,
  `telemetry`, `startup_residency` and `tasks` (the v0.2 fields stay). A port that cannot be
  bound exits 1.
- Subcommands (T3.1): `saltnitor daemon`, `saltnitor tui` (the default), `saltnitor config check`
  (validates and prints the effective config with secrets shown as `***`; exit 0 valid, 2
  invalid), global `--json`. Commands for later phases (`bench`, `runtime`, …) exit 1 with
  "not available in this version". Exit codes: 0 ok, 1 error, 2 usage/config, 3 daemon
  unreachable, 4 unauthorized, 5 rejected, 6 verification failed.

### Removed
- `legacy.zip` (pre-control-API sources from May 2026): every file matched a committed
  revision of `src/` (checked with `git log --all -p -- src/`), so the archive was dropped
  without a tag.
- Tracked local state (`.saltnitor_history`, a crash dump, `.vscode/`) — now ignored.

### Changed
- `Contributing_Guidelines.md` → `CONTRIBUTING.md`.

## [0.2.0] — 2026-10-09

Phase 1 hardening. Breaking changes are under **Changed**. Defect ids refer to
`docs/specs/vnext/baseline/DEFECTS.md`; only defects that landed with a test or a CI gate are listed.

### Security
- **Breaking:** bearer authentication is enforced on every `/v1` route whenever a control token is configured (BD-03). At 0.1.0 `/v1/status`, `/v1/models` and `/v1/chat/completions` were open, so an agent configured with a dummy API key now gets `401 UNAUTHENTICATED`; set the agent's API key to the control token. Errors are JSON envelopes.
- **Breaking:** `?token=` is rejected by default; `allow_query_token = true` re-enables it for `GET /v1/ensure/stream` only, and the value is redacted from logs (BD-04).
- Secrets come from the environment or a private file: `control_token_env`, `control_token_file` (mode 0600, owned by you), `client_key_env`. A literal `control_token` still works with a deprecation warning. Configured tokens are redacted from logs and crash dumps.
- Client credentials are never forwarded to llama-server; `infer_bearer` is the only upstream credential.
- The previous default API key and the hardcoded `/home/...` paths are gone from the sources (BD-06, BD-07); `scripts/check-invariants.sh` guards against their return. Rotate any key that ever equalled the previous default.
- Known limit until the admin scope lands (P3): a holder of an inference token can send `force` on `POST /v1/ensure` and bypass the VRAM oracle (see SECURITY.md).
- Type errors in `config.toml` on credential keys (`control_token`, `infer_bearer`, `control_token_env`, `*_token`, `*_bearer`, `*_key`) print the found type only, never the value.

### Changed
- **Breaking:** configuration is strict. A syntax error, wrong type or unknown key prints file, line and key and exits with status 2 instead of falling back to defaults (BD-01). New `--config <path>` flag.
- **Breaking:** the `SUDO_USER` config-directory switching is removed; the config file is `--config`, `$XDG_CONFIG_HOME/saltnitor/config.toml` or `~/.config/saltnitor/config.toml`.
- **Breaking:** `router_ini` must be set for the tuner to write anything; there is no default path (BD-06).
- **Breaking:** an unknown path or a wrong method is `404 ENDPOINT_NOT_SUPPORTED` (it was `405` for a wrong method at 0.1.0).
- **Breaking:** the inspector `x` key no longer kills by name. `x` terminates and `X` kills the selected PID, with a `y/N` confirmation for the kill (BD-05).
- Process control acts on the process, never on a thread or a list position: thread entries are not listed and are refused as targets, the Processes cursor follows the selected PID across re-sorts (and clears when it exits), and a `pidfd_open` failure other than "kernel too old" is surfaced instead of falling back to a PID-based `kill`.
- Which key goes to which hop: the interrogator uses `client_key_env` against Saltnitor; Saltnitor uses `infer_bearer` towards llama-server; the TUI hot-swap's direct warm-up call to the router also uses `infer_bearer` (never the client key), only when the tuner's API Key toggle is on, and never to a non-loopback `host`.
- Background failures are reported instead of swallowed: `sudo systemctl` start/stop/restart (with stderr), history writes, `nvidia-smi` failures (GPU values read `n/a`, never `0`), and interrogator transport, HTTP-error and mid-stream failures.
- Extractor rejections on `/v1/ensure` and `/v1/ensure/stream` (bad JSON, missing `Content-Type`, wrong shape, over-limit body) are JSON error envelopes with the request id.
- The proxy streams responses chunk by chunk instead of buffering them (BD-02). Request bodies up to 32 MiB (`max_body_bytes`) are accepted (BD-24). New `[timeouts]` and `[process]` sections.
- Errors from the control API use one JSON envelope with documented codes and statuses; oracle rejections are 507 on every route (BD-29).
- The interrogator sends its request through Saltnitor's own endpoint with the client key and reports measured rates from the runtime's `timings`, else `est.`/`n/a` (BD-18).
- The interrogator history moved from `./.saltnitor_history` to `$XDG_STATE_HOME/saltnitor/history` (default `~/.local/state/saltnitor/history`) (BD-21).
- The tuner window is titled `router.ini Tuner` (BD-30).
- `Cargo.lock` is tracked and CI builds with `--locked` (BD-08); CI runs the test suite and the invariant scan (BD-10); the release workflow no longer uses the archived upload action (BD-11).
- README, CHANGELOG and SECURITY rewritten against a claims ledger (`docs/specs/vnext/evidence/claims.md`) (BD-22).

### Upgrading from 0.1.0
1. Add `router_ini = "/path/to/router.ini"` to `config.toml`; without it the tuner refuses to write anything and there is no default path.
2. Move secrets out of `config.toml`: set `control_token_env` (the name of an environment variable) or `control_token_file` (mode 0600, owned by you). A literal `control_token` still works with a deprecation warning. Set `client_key_env` for the interrogator.
3. Point every agent's API key at the control token. `/v1/status`, `/v1/models` and `/v1/chat/completions` were open at 0.1.0 and now require it; a wrong method or unknown path is `404`, and `?token=` is ignored unless `allow_query_token = true` (and then only on `GET /v1/ensure/stream`).
4. Rotate any key that ever equalled the previous default key; it is no longer in the sources, but it was public.
5. Fix `config.toml` before starting: unknown keys and wrong types now exit with status 2 instead of falling back to defaults. Use `--config <path>` to choose the file; the `SUDO_USER` directory switch is gone.
6. `.saltnitor_history` is not migrated. Copy it to `$XDG_STATE_HOME/saltnitor/history` (default `~/.local/state/saltnitor/history`) if you want to keep it.

### Fixed
- BD-01, BD-02, BD-03, BD-04, BD-05, BD-06, BD-07, BD-08, BD-09, BD-10, BD-11, BD-15 (control-API bind failures are reported), BD-16 (no panicking `unwrap`/`expect` on fallible paths), BD-18, BD-21, BD-22, BD-24, BD-26 (preflight no longer requires `killall`), BD-29, BD-30.
- Not fixed in this release: BD-12 (`main()` size), BD-13, BD-14, BD-17 (draft model, context shift, metrics and API Key tuner controls are still not written), BD-19, BD-20, BD-23, BD-25, BD-27, BD-28, BD-31, BD-32, BD-33, BD-34.

### Removed
- `killall`, and every kill-by-name path (BD-05).
- The literal API key and home-directory paths in the sources and scripts.
- README claims that the tuner "generates `router.env`" and links to `integrations/INTEGRATION.md`, which never existed in the tree (BD-22).

## [0.1.0] — 2026-05-23
Baseline (`master` @ `c89f278`). See `docs/specs/vnext/baseline/`.
