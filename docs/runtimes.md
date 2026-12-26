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
only `~/ai-runtimes/codacus-testing`.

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
the active streams (`--force` cancels them) and holds new requests until it is done. Ctrl-C gives
up: the main runtime is restored and no record is stored. `lazyllama service stop --yes` also ends
the validation, and the runtime then stays stopped.

The profile is the first served profile that the candidate can run and whose model file exists:
the resident one, then the profiles of the candidate by ID, then `daemon.fallback_profile`, then
the others by ID.

The checks are: `/health` answers, the model is ready, and one streamed chat returns at least one
delta with text and ends with `[DONE]`. The text is not judged. A pass proves the protocol, not
stability. The benchmark comparison with the stable build comes later.

## Records

Each validation writes one file to `<storage.data_dir>/validation/`. Without
`storage.data_dir`, the directory is `$XDG_STATE_HOME/lazyllama/validation/`
(`~/.local/state/lazyllama/validation/`). Files have mode 0600 and are never overwritten. A record
holds the runtime ID, the SHA-256 of the executable and of the `libllama*`/`libggml*` files beside
it, the fingerprint, the result and its checks, the model file's SHA-256, the resolved profile and
environment (secrets redacted), and the hardware.

`runtime promote` hashes the candidate again. It refuses with `VALIDATION_REQUIRED` when:

- no record matches this exact executable and these libraries (a rebuild needs a new validation);
- the newest record of this build is a failure;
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

Promotion copies paths, not files. When the target then points into the testing directory, the
next build there changes the stable runtime without a validation. Give each validated build its
own directory (for example, copy `codacus-testing` before you validate it) when you want the
stable build to stay as it is. For the same reason, `previous` is a way back only while the files
it names are still there.

## Roll back by hand

1. Copy the keys of `[runtimes.<target>.previous]` into `[runtimes.<target>]`.
2. Remove a key from `[runtimes.<target>]` that `previous` does not have.
3. Remove the `previous` table.
4. Run `lazyllama config reload`, then `lazyllama service restart`.
