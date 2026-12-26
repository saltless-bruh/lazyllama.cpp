# fake-llama-server

Test-only stand-in for `llama-server` (REQ-TST-011). Never released (`publish = false`).

## In-process (fast HTTP tests)

    let fake = fake_llama_server::spawn(Scenario::default().with_model("A", true)).await;
    // point the code under test at fake.base_url(); inspect fake.recorder / fake.loaded()

## As a process (argv, env, --help, crashes, OOM)

Inside this crate's tests: `env!("CARGO_BIN_EXE_fake-llama-server")`.
From other crates' tests: run `cargo build -p fake-llama-server` first, then use
`<target-dir>/debug/fake-llama-server` (target dir = `$CARGO_TARGET_DIR` or `<workspace>/target`).

    FAKE_SCENARIO=path/to/scenario.toml   scenario (see src/scenario.rs for every field)
    FAKE_RECORD=path/to/events.jsonl      append argv/env/request/disconnect/crash events
    FAKE_HELP_FIXTURE / FAKE_VERSION_FIXTURE   text printed for --help / --version

Sidecar files (T4.0): a runtime that starts with a hermetic environment loses `FAKE_*`. When a variable is
unset, the binary uses `<its own path>.<suffix>` if that file exists: `.scenario.toml`, `.help.txt`,
`.version.txt`, `.record.jsonl` (create it empty; it is appended to) and `.start_delay_ms` (the value of
`FAKE_START_DELAY_MS`). If the file beside the binary is missing, the same name without the binary's prefix
(`scenario.toml`, `help.txt`, ...) in the working directory is used: the daemon's runtime inherits its
directory. A variable always wins.
`--no-models-autoload` on the command line (or `no_autoload = true` in the scenario) makes a chat request for a
model that is not loaded fail with 400 and record `autoload_refused {model}`; `/models/load` still loads. A `[[models]]` entry with `never_loads = true` accepts `/models/load` and then
reports `loading` for ever (a hung load). The
default `--help` lists `--models-preset` and `--models-max` (a router), not `--no-models-autoload`: the help
fixtures under `tests/fixtures/runtimes/` list all three.
`argv` and `env` records carry the fake's `pid`, so a record file shared by several processes can be
told apart. `POST /v1/embeddings` and `POST /v1/rerank` answer a small fixed JSON body by default, or the
body of a `status` route in the scenario; every request is recorded.

Prints `FAKE_LISTENING <addr>` on stdout once bound (`--port 0` picks a free port).
Exit codes: 1 OOM rule or bind failure · 2 bad scenario/record/fixture file · 101 `crash_after`.
Only env vars starting with LLAMA_, GGML_, CUDA_, HIP_, FAKE_ are recorded; the
Authorization header value is never recorded.

## Scenario TOML

    models_shape = "status_object"   # or "legacy"
    max_loaded = 1
    [[models]]
    id = "A"
    loaded = true
    [routes."POST /v1/chat/completions"]
    kind = "chunks"            # status | chunks | raw_chunks | hang_before_headers | crash_after | malformed
    items = ["a", "b"]
    delay_ms = 200

The top-level `hold_stream_until = "PATH"` (off by default) makes a `chunks` stream, and the
default chat stream, hold back its last piece (for a chat, `[DONE]`) until that file exists. A test
then decides when the stream ends; a client that goes away ends the wait. A `crash_after` stream is
held the same way before its last piece.

`raw_chunks` streams the `items` byte pieces verbatim (no SSE wrapping): the first at once, then
`delay_ms` before each later one. Optional `code` (default 200), `content_type` (default
`text/event-stream`) and `headers` (list of `[name, value]` pairs, e.g. hop-by-hop ones the proxy
must drop):

    [routes."POST /v1/chat/completions"]
    kind = "raw_chunks"
    items = ["data: A\n\n", "data: B\n\n"]
    delay_ms = 2000
    headers = [["x-fake-upstream", "1"]]

Each piece records `chunk_sent {path, index, t_unix_ms}` (wall-clock, for measuring proxy latency).
A client that goes away mid-stream records `disconnect`. In-process, `Handle::in_flight()` counts
raw-chunk streams still open.

## Record / replay (real-world check, CR-2)

    fake-llama-server record --upstream http://127.0.0.1:8080 --out DIR [--baseline DIR] [--bearer-env VAR]

Read-only GETs only. Saves sanitized bodies + manifest.json and prints a LIVE/DOWN/DEGRADED
and SHAPE-OK/SHAPE-DRIFT table. A scenario with `replay_from = "DIR"` serves those bodies.
