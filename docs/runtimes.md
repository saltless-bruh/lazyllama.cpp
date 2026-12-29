# Runtimes and channels

A runtime is a llama.cpp build that you made and that `[runtimes.<id>]` in the config names.
LazyLlama starts it. It never fetches, builds or edits one: it runs no `git`, `cmake` or `make`
and writes nothing into a runtime directory.

## Channel layout

```
~/ai-runtimes/
  upstream/          upstream llama.cpp, the fallback
  codacus-stable/    the fork build you use
  codacus-testing/   the next build of the fork, rebuilt at will
```

```toml
[runtimes.codacus-stable]
type = "llama.cpp"
root = "~/ai-runtimes/codacus-stable"
server = "~/ai-runtimes/codacus-stable/build/bin/llama-server"
moe_trace = "~/ai-runtimes/codacus-stable/build/bin/llama-moe-trace"
channel = "stable"

[runtimes.codacus-testing]
type = "llama.cpp"
root = "~/ai-runtimes/codacus-testing"
server = "~/ai-runtimes/codacus-testing/build/bin/llama-server"
moe_trace = "~/ai-runtimes/codacus-testing/build/bin/llama-moe-trace"
channel = "testing"
```

The layout is a convention. LazyLlama reads only the paths in the config.

`examples/runtimes/build-codacus.sh` builds the testing channel. You run it by hand. It writes
only under `~/ai-runtimes/codacus-testing`. Each commit has its own source tree (`src-<commit>`, a
git worktree) and its own build directory (`build-<commit>`). The script
marks a finished directory and does not build it again. It prints the `server`, `bench`,
`moe_trace` and `root` lines for the testing runtime; `server` in the example above is then
`~/ai-runtimes/codacus-testing/build-<commit>/bin/llama-server`.

In managed mode a new `[runtimes.<id>]` table needs a daemon restart: a reload alone does not add
it, and `config.pending_restart` lists it. In external mode a reload adds it.

## Capabilities

Before each start the daemon reads the runtime's `--help` and `--version`, looks for the
`moe_trace` executable and scans the binary and its libraries for two environment names. The
result is the capability set. `lazyllama runtime list` shows each capability with where it came
from and the evidence. LazyLlama does not take a capability from the name of a runtime.

A profile that needs a capability that its runtime does not have stops the start with
`RUNTIME_CAPABILITY_MISSING`, and nothing is spawned. These capabilities come from the text of
`--help`:

| Capability | The help must list | Variant |
|---|---|---|
| `moe_cache` | `--moe-cache-slots` or `--moe-cache` | `slots` (experts per layer) or `mib` |
| `moe_cache_profile` | `--moe-cache-profile` | none |
| `async_cpu_split` | `--no-sched-async-cpu` | `default-on` or `default-off`, from the help's default |
| `mtp` | the value `draft-mtp` of `--spec-type` | `draft-mtp` |
| `turboquant_kv` | a `turbo*` value of `--cache-type-k` or `--cache-type-v` | the `turbo*` names |

The capture of the Codacus `perf` build 27c54b4bb lists all five (with `slots`). The capture of
upstream 8cef8201a lists none. `capability_overrides` sets one by hand, see [configuration](configuration.md#runtimesid). Details
of the probe are in [operations](operations.md).

## Switching

```
lazyllama runtime list
lazyllama runtime use codacus-stable
lazyllama profile apply <id>
```

`runtime use` switches to another runtime, and `profile apply` to another profile, which can be of
another runtime. Both need managed mode. Both check the target first, wait for the active streams
(`--force` cancels them) and say what they will do. See
[cli](cli.md#switching-runtimes-and-applying-profiles). `daemon.default_runtime` names the runtime
of the next daemon start.

`runtime use` with the runtime that runs now changes nothing while the process holds what the
config gives: the same build, env, preset and command line. Else it restarts the runtime.

## Helpers

`[helpers.<id>]` describes an embedding or rerank model that runs on the CPU beside the main
runtime ([configuration](configuration.md#helpersid)). [Helper routes](#helper-routes) says how
a client uses it.

```
daemon start ─▶ model readable? ─▶ flags in --help? ─▶ port free? ─▶ guard ─▶ llama-server (CPU)
                     │ no                │ no               │ no              │
                     ▼                   ▼                  ▼                 ▼
                unavailable         unavailable        unavailable     starting ─▶ ready
                (tried again)   (until the binary or   (tried again)        ▲          │ exit
                                 the config changes)                        └ restarting ◀┘
```

- Each helper is its own process tree under `lazyllama runtime-guard`, in managed mode only. It
  ends with the daemon, within 2 s also after `kill -9`.
- Its command line is `--model <file> --alias <id>`, the role flag (`--embedding` or
  `--embeddings`; `--rerank` or `--reranking` with `--pooling rank`), `--n-gpu-layers 0`,
  `--threads` and `--ctx-size` when set, `--host 127.0.0.1`, `--port` and `--api-key-file`. The
  flags before `--host` are passed only as `--help` of its runtime lists them, except `--model`
  and `--alias`. A flag that is not listed gives `RUNTIME_CAPABILITY_MISSING` and no process.
- Its env is that of the runtime plus `process_env`, and then `CUDA_VISIBLE_DEVICES=""`. Of the
  variables that the help of the build names, a helper takes only those for CPU tuning
  (`--threads`, `--threads-http`, `--ctx-size`, `--batch-size`, `--ubatch-size`, `--parallel`,
  `--cont-batching`, `--pooling`, `--flash-attn`, `--cache-type-k`, `--cache-type-v`), memory and
  loading (`--mlock`, `--mmap`, `--direct-io`, `--load-mode`, `--numa`), `--timeout`, `--offline`
  and the log format (`--log-colors`, `--log-prefix`, `--log-timestamps`, `--log-verbosity`).
- Every other one is left out of the runtime's `env`, with one log line: GPU layers and devices,
  `--override-tensor`, the draft model, the multimodal projector, router mode, the model source
  and the API key among them. In `process_env` it is refused (`CONFIG_INVALID`), and the helper
  stays `unavailable` until a daemon restart.
- Left out or refused in the same way, named by the help or not: a non-empty
  `CUDA_VISIBLE_DEVICES`, `HIP_VISIBLE_DEVICES`, `ROCR_VISIBLE_DEVICES`, `GPU_DEVICE_ORDINAL`,
  `GGML_VK_VISIBLE_DEVICES`, `ONEAPI_DEVICE_SELECTOR` or `ZE_AFFINITY_MASK`, every
  `LLAMA_ARG_*DEVICE*`, every `MTMD_*`, every `AIP_*` (it can move the listener), and
  `LLAMA_ARG_LOG_FILE` and `LLAMA_LOG_FILE` (the helper would write over the main runtime's
  log; its own output is in the daemon log). Any other variable that the help does not name (a
  `GGML_*` one, for example) passes unchanged, and is not checked.
- What is guaranteed about the GPU: no layer is offloaded (`--n-gpu-layers 0`) and no CUDA
  device is visible. When the help of the build lists `--device` with the value `none`, the
  helper also gets `--device none`, so no device of any backend is selected for its model. When
  it does not, the helper is started without it and the daemon log says so: such a build can use
  a non-CUDA GPU (Vulkan, SYCL, HIP) for single operations. This rests on the llama.cpp sources;
  it was not run on a non-CUDA build.
- Its key is random for each daemon start, in `$XDG_RUNTIME_DIR/lazyllama/helper-<id>.key` (0600).
- `/v1/status.helpers.<id>` has `role`, `state`, `pid` (the guard), `port`, `health`, `restarts`
  and `reason`. The daemon log has the command line and every output line of the helper.
- A helper is `ready` only when the process that answers on its port is one of its own. The
  daemon asks `ss`, for at most 2 s. If `ss` is missing, fails or names no process, or another
  process listens, the helper is not `ready`; `reason` and the log say which, also when the
  helper is ended at the load timeout.
- A helper that exits, or is not `ready` within the load timeout (a fixed 300 s, not a config
  key), is started again after
  2 s, doubling to 60 s. After it was ready for longer than 60 s the delay is 2 s again.
- Nothing that starts, stops or switches the main runtime touches a helper, and a helper never
  makes the daemon `DEGRADED`. A helper takes a changed `[runtimes.<id>]` at its own next start;
  until then a reload lists `runtimes.<id>.<key> (helper <id>)` in `pending_restart`.

### Helper routes

```
client ─▶ auth ─▶ body ≤ max_body_bytes ─▶ read "model" ─▶ helper of the route, ready and healthy
                                                             └─▶ 127.0.0.1:<port>, the helper's key
```

`POST /v1/embeddings` goes to a helper with `role = "embedding"`, `POST /v1/rerank` to one with
`role = "rerank"`. `model` is the helper ID, exactly as configured. The request and the answer
pass byte for byte, and the answer is streamed. The client's credentials
(`Authorization`, `Cookie`, `Proxy-Authorization`, `X-Api-Key`) stop at the daemon. Neither route waits for a load, a switch or the main runtime.

```bash
curl -H 'Authorization: Bearer <key>' -H 'Content-Type: application/json' \
  http://127.0.0.1:8765/v1/embeddings -d '{"model":"<helper-id>","input":"text"}'
curl -H 'Authorization: Bearer <key>' -H 'Content-Type: application/json' \
  http://127.0.0.1:8765/v1/rerank -d '{"model":"<helper-id>","query":"q","documents":["a","b"]}'
```

| Answer | When |
|---|---|
| 404 `ENDPOINT_NOT_SUPPORTED` | no helper of the route's role runs (always so in external mode) |
| 404 `MODEL_NOT_FOUND` | `model` names no helper of that role |
| 503 `MODEL_BUSY` with `Retry-After` | the daemon already holds as many request-body bytes as it takes ([limits](operations.md#limits)) |
| 503 `RUNTIME_UNHEALTHY` | the helper is not ready and healthy; the message gives its state and reason |
| 502 `RUNTIME_UNHEALTHY`, 504 `UPSTREAM_TIMEOUT` | the connection to the helper failed or it answered too late, as for chat |

The request log line names the helper (`helper=<id>`). Bodies are not logged. A body that is not
JSON or has no `model` is answered as the chat route answers it.

## Validate, then promote

```
build testing ──▶ runtime validate testing ──▶ record ──▶ runtime promote testing --to stable
                   (scratch start, one chat)                (config edit, backup, previous)
                                                                        │
                                         stable starts the new build ◀──┘  service restart
```

1. Build into the testing channel.
2. Run `lazyllama runtime validate codacus-testing`.
3. Run `lazyllama runtime promote codacus-testing --to codacus-stable`.
4. Run the command that the output names, to start the new build.

`runtime validate` needs managed mode. The machine has one GPU, so only one runtime runs at a
time. The command stops the main runtime, starts the candidate on a free loopback port with a
preset of its own, and then restores what ran before, with its model. It says so first, waits for
the active streams (`--force` cancels them) and holds new requests until it is done. The restore
runs the executable that ran before, even if the config names another one by then, and warns when
that file has other bytes by now. If the model that the runtime holds cannot be read, nothing is
stopped. Ctrl-C gives
up: the main runtime is restored and no record is stored. `lazyllama service stop --yes` also ends
the validation, and the runtime then stays stopped.

The profile is the first served profile that the candidate can run and whose model file exists:
the resident one, then the profiles of the candidate by ID, then `daemon.fallback_profile`, then
the others by ID.

The checks are: `/health` answers, the server refuses a key that is not the scratch run's own,
the model is ready, and one streamed chat returns at least one delta with text and ends with
`[DONE]`. The chat has `daemon.timeouts.first_byte_ms` plus `idle_ms` in total. The text is not judged. A pass proves the protocol, not
stability. The benchmark comparison with the stable build comes later.

## Records

Each validation writes one file to `<storage.data_dir>/validation/`. Without
`storage.data_dir`, the directory is `$XDG_STATE_HOME/lazyllama/validation/`
(`~/.local/state/lazyllama/validation/`). Files have mode 0600 and are never overwritten. A record
holds the runtime ID, the SHA-256 of the executable and of the `libllama*`, `libggml*` and
`libmtmd*` files beside it, the fingerprint, the result and its checks, the model file's SHA-256,
the resolved profile and environment (secrets redacted), and the hardware. Libraries in other
directories are not covered. An entry of those names that cannot be read stops validation and
promotion.

`runtime promote` hashes the candidate again. It refuses with `VALIDATION_REQUIRED` when:

- no record matches this exact executable and these libraries (a rebuild needs a new validation);
- the newest record of this build is a failure;
- the record that passed is incomplete (another record version, or a field or check is missing);
- a damaged record of this build is newer than its pass (the message names the file).

## What promotion changes

It copies `server`, `bench`, `moe_trace`, `root`, `branch`, `repository` and
`capability_overrides` from the candidate to the target, as they are written. A key that the
candidate does not have is removed. `type`, `env`, `channel` and `preset_globals` of the target
stay. The validation ran with the candidate's `env`, so the output says when the two differ.
Comments, order and all other bytes of the file stay. A numbered backup
(`config.toml.promote.bak`) is made first.

The replaced build is kept in `[runtimes.<target>.previous]`, one level deep. When the target has
the candidate's build already, nothing is written and `previous` stays:

```toml
[runtimes.codacus-stable.previous]
server = "~/ai-runtimes/codacus-stable-old/build/bin/llama-server"
```

Promotion copies paths, not files: after it, the target and the candidate use the same files, and
the output says so. A build that a runtime or its `previous` names must not be deleted or
rebuilt. A rebuild in place changes the stable runtime without a validation, and `previous` then
cannot give the earlier build back. The build script keeps each commit in its own directory for
this reason, so disk use grows with each commit; remove only directories that no table names.
`root` names the source tree that the `commit` and `branch` of a fingerprint are read from. Give
each build the tree it was made from, as the script does. The fingerprint checks the tree against
the commit in the binary's `--version` text:

| `--version` and the tree | `commit` | `branch` |
|---|---|---|
| agree | the full SHA of the tree | of the tree |
| disagree (the checkout moved on) | the short commit of the binary; `commit_source` names both | the configured `branch`, else `null` |
| `--version` has no commit | the SHA of the tree; `commit_source` says it is not confirmed | of the tree |
| no readable tree | `null`; `commit_source` names the binary's commit | the configured `branch`, else `null` |

A tree from the script is detached, so its branch is `null` unless `branch` is set. The hashes
identify the build.

No comment of the file is deleted: a comment whose key or table goes moves under the header of
the target's table. A target without a `[runtimes.<target>]` header is refused in that case.

## Roll back by hand

1. Copy the keys of `[runtimes.<target>.previous]` into `[runtimes.<target>]`.
2. Remove a key from `[runtimes.<target>]` that `previous` does not have.
3. Remove the `previous` table.
4. Run `lazyllama config reload`, then `lazyllama service restart`.
