# Brief — G4 acceptance tests (T4.0)

You are the **independent author** of the Phase 4 gate tests. You will not implement Phase 4.
Read `CLAUDE.md`, then `docs/specs/vnext/tasks.md` (T4.0 and the "Gate G4" table), then these
requirements in `docs/specs/vnext/requirements.md`: REQ-RT-003, REQ-RT-004, REQ-RT-005, REQ-RT-006,
REQ-RT-008, REQ-RT-010, REQ-RT-013, REQ-RT-021, REQ-RT-023, REQ-CFG-005, REQ-CFG-009, REQ-CFG-010,
REQ-CFG-014, REQ-PRX-021, REQ-MIG-007/AC1 and AC7, REQ-TST-012, REQ-TST-014, and Appendix C.
Do **not** read the implementation design or plan: your tests come from the requirements and the
interface below.

Phase 4 makes the runtime data instead of code. A config can name several `llama-server` builds
(`[runtimes.<id>]`); Saltnitor learns what each build supports only by probing it (`--help`,
`--version`), rejects a profile the build cannot run **before** starting anything, switches builds
with one CLI command, and runs CPU-only helper models (embedding, rerank) that a chat-model switch
never stops. Your tests decide whether that is true.

## The interface you may rely on (fixed by the design)

**Config v2** (`schema_version = 2`; a file without it is v1 and still loads, converted in memory):

```toml
schema_version = 2
[daemon]
port = <saltnitor control port>
default_runtime = "a"              # runtime started at daemon start
[security]
require_auth = false               # allowed because every listener is loopback
[upstream]
port = <main runtime port>         # loopback only
[runtimes.a]
type = "llama.cpp"
server = "/path/to/llama-server"
env = { FAKE_HELP_FIXTURE = "...", FAKE_SCENARIO = "...", FAKE_RECORD = "..." }
[profiles.A_STD]                    # IDs keep their case: ^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$
runtime = "a"
model = "/path/model.gguf"          # must exist and start with the 4 bytes "GGUF"
ctx_size = 4096                     # typed params per Appendix D: ctx_size, ngl, n_cpu_moe, …
serve = true
[helpers.embed]
role = "embedding"                  # or "rerank"
runtime = "a"
model = "/path/embed.gguf"
port = <helper port>
```

- **Hermetic env (REQ-RT-021):** a runtime gets an empty env plus a small allowlist plus its
  `env` table. The daemon's own `FAKE_*` variables do **not** reach it. Put every `FAKE_*`
  variable in `[runtimes.<id>.env]`. The daemon runs `--help` / `--version` probes with the same
  env, so `FAKE_HELP_FIXTURE` / `FAKE_VERSION_FIXTURE` there select the probe text.
- **Generated preset:** in router mode the daemon writes the preset to
  `$XDG_STATE_HOME/saltnitor/presets/*.ini` (or `~/.local/state/saltnitor/presets/`) and starts
  the runtime with `--models-preset <that file> --models-max 1`. Profile IDs are the section names.
- **CLI** (all with `--config FILE`; `--json` prints one JSON object; exit codes 0 ok, 1 error,
  2 usage/config, 3 offline, 5 rejected):
  - `saltnitor runtime list --json` → `{"runtimes":[{"id","active":bool,"available":bool,
    "fingerprint":{"commit":str|null,"binary_sha256":str|null},"capabilities":{"<name>":
    {"present":bool,"provenance":str,"evidence":str}}}]}`. Capability names are Appendix C names
    (plus `embedding` and `rerank` for the helper roles).
  - `saltnitor runtime use <id> [--force]` → exit 0 when the daemon now runs `<id>`.
  - `saltnitor profile apply <id>` → exit 0, or exit 5 with
    `{"error":"RUNTIME_CAPABILITY_MISSING","message":…}` (message names the unsupported params).
  - `saltnitor runtime promote <candidate> --to <target>` → exit 5 with `VALIDATION_REQUIRED`
    when no passing validation record matches the candidate's current binary hash.
  - `saltnitor config migrate --config FILE [--router-ini PATH]` → rewrites FILE as v2, keeps a
    backup next to it, exit 0.
- **HTTP:** `POST /v1/chat/completions` (main runtime), `POST /v1/embeddings` and
  `POST /v1/rerank` (helpers, selected by the body's `model` = helper ID), `GET /v1/status`
  with `helpers: {"<id>": {"role","state","pid","port"}}` and the main runtime's PID.

## What to prove (files `tests/acceptance/g4_*.rs`)

Use two "runtimes" built from the same `fake-llama-server` binary: copy it to two directories
(`rt-a/llama-server`, `rt-b/llama-server`; append a few bytes to copy B so their SHA-256 differ).
Give each a different help text through `FAKE_HELP_FIXTURE`: write two small help files under
`tests/fixtures/runtimes/fake-a/` and `fake-b/` in llama-server's `--help` style. A has
`--models-preset`, `--models-max`, `--no-models-autoload`, `--alias`, `--n-gpu-layers`,
`--ctx-size`, `--n-cpu-moe`, `--override-tensor`, `--jinja`, `--embedding`, `--pooling`,
`--rerank`. B is the same **without** `--n-cpu-moe` and `--override-tensor`.

1. **Capabilities exact** (REQ-RT-003/AC1, REQ-RT-004/AC1, REQ-RT-005/AC2): `runtime list
   --json` shows, for each runtime, exactly the Appendix C capabilities its help text supports
   (`present` true/false as expected, provenance `probe:help`), and they differ between A and B
   as the help texts do. Also: rename the runtime id (`a` → `codacus-stable`) with the same help
   text and the set does not change (REQ-RT-003/AC2: nothing is inferred from id or path).
2. **Unsupported → no spawn** (REQ-RT-008/AC2): a profile on B with `n_cpu_moe` set.
   `profile apply` exits 5 with `RUNTIME_CAPABILITY_MISSING` naming `n_cpu_moe`, and runtime B's
   `FAKE_RECORD` file gains no `argv` line (no process was started), and the main runtime PID is
   unchanged.
3. **Switch A→B→A via CLI** (REQ-RT-010/AC1): `runtime use b`, chat request succeeds and is
   recorded by B; `runtime use a`, chat request recorded by A. The config file and the repo are
   byte-identical before and after.
4. **Runtime SHA visible** (REQ-RT-006/AC1): `runtime list --json` shows each runtime's
   `binary_sha256`, equal to the SHA-256 you compute of its `server` file.
5. **Promotion guarded** (REQ-RT-013/AC1): `runtime promote b --to a` with no validation record
   → exit 5, `VALIDATION_REQUIRED`, config file unchanged.
6. **Migration lossless** (REQ-CFG-010/AC2, AC3, REQ-MIG-007/AC7): a v1 config plus
   `tests/fixtures/router/known-good.ini` (sections such as `[A_STD]`). (a) `config migrate`
   exits 0, a backup exists, the file now has `schema_version = 2`. (b) The daemon started on the
   migrated file generates a preset that is semantically equal to `known-good.ini`: same section
   names (case kept), same key/values (compare parsed, not bytes). (c) The **unmigrated** v1 file
   also starts the daemon, the file is byte-identical afterwards, and a chat request with
   `"model":"A_STD"` is served (REQ-MIG-007/AC1).
7. **Helper survives switches** (REQ-RT-023/AC1, AC2, AC4; REQ-PRX-021/AC1): an embedding helper
   on runtime A. Its argv (from its record) contains `--embedding` and `--n-gpu-layers 0`, and its
   env contains `CUDA_VISIBLE_DEVICES=` (empty). Note its PID; do `runtime use b`, `runtime use a`;
   the helper PID is the same and alive. `POST /v1/embeddings` with `"model":"embed"` returns the
   fake's body byte-for-byte; a `model` that names no helper → 404 `MODEL_NOT_FOUND`.
8. **Compositional** (REQ-TST-014): one flow — migrate the v1 config → start the daemon → stream a
   chat completion through runtime A (all chunks, `[DONE]`) → `runtime use b` → stream again
   through B → embeddings through the helper, whose PID never changed.
9. **Traceability:** every test carries `/// Verifies: REQ-…/ACn`.

## Harness facts and changes you own

- `tests/acceptance/main.rs` lists one module per gate file; add yours. Reuse `harness.rs`
  (throw-away `$HOME`, own `XDG_RUNTIME_DIR`); also give every daemon its own `XDG_STATE_HOME`.
  Existing `g1_`–`g3_` test bodies stay byte-identical.
- **Fake runtime additions** (`tools/fake-llama-server`, keep every existing scenario unchanged,
  add unit tests in that crate): `POST /v1/embeddings` and `POST /v1/rerank` returning a
  scenario-provided body (default: a small fixed JSON) and recording the request; the default
  help text gains `--embedding`, `--pooling`, `--rerank`.
- `scripts/gate.sh`: add `gate_g4` in the style of `gate_g3` with the G4 rows from `tasks.md`
  (row 2 `cargo test --test acceptance --locked g4_`, row 3 `MANUAL` pointing at the T4.4/T4.5
  tests, row 4 `scripts/check-invariants.sh`, row 5 `spec_lint.py --tests --phase P4`, D1, D2
  and V `MANUAL`), and wire `G4)` into the `case`.
- **CI:** the `acceptance` job must stay green while G4 is red by design: run the suite with
  `-- --skip g4_` as the blocking step and the `g4_` tests in a separate step with
  `continue-on-error: true` (same pattern as G3).

## Expected red run (record it in `tests/acceptance/README.md` under "G4 red run")

At the current head there is no `runtime` / `profile apply` / `config migrate` command (the CLI
exits 1 "not available in this version"), and a `schema_version = 2` file is rejected as
`CONFIG_INVALID` (exit 2). So every `g4_` test fails for one of these reasons. Record which test
fails and why. Nothing may fail for another reason (a panic in your harness, a wrong path, an
unintended timeout).

## Rules

- Files: `tests/acceptance/g4_*.rs`, `tests/acceptance/main.rs`, `tests/acceptance/harness.rs`,
  `tests/acceptance/README.md`, `tests/fixtures/runtimes/fake-a/**`, `tests/fixtures/runtimes/fake-b/**`,
  `scripts/gate.sh`, `.github/workflows/ci.yml` (acceptance job only), `tools/fake-llama-server/**`
  (the additions above only). Do not touch `src/`.
- No test touches a GPU, the live router, the network, `~/ai-models`, `~/ai-runtimes` or the
  operator's running daemon on 127.0.0.1:8765. Pick free ports.
- Signal exact PIDs only (INV-09); never `pkill`/`killall`. Every process a test starts is killed
  in `Drop`, even when the test fails.
- Every wait has a deadline. Budgets come from the spec where it gives one.
- Work on a local branch `p4/acceptance` from `vnext`, commit with a `Protected-change:` trailer and
  `Task: T4.0`. Do not push and do not open a PR: the operator reviews the branch locally.
