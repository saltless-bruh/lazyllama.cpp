# Configuration reference (schema v2)

LazyLlama reads `$XDG_CONFIG_HOME/lazyllama/config.toml`, else
`~/.config/lazyllama/config.toml`, or the file that `--config` names. A file with
`schema_version = 2` is described here. A file without it, or with `1`, is v1: it still loads, and
[upgrade](upgrade.md) says how to convert it. An example is in `examples/config/config.toml`.

```
config.toml ──┬─ [daemon] [security] [storage] [upstream] [oracle]
              ├─ [runtimes.<id>]   the llama.cpp builds
              ├─ [profiles.<id>]   what to run (or profiles/<id>.toml beside the file)
              └─ [helpers.<id>]    embedding and rerank models on the CPU
```

`lazyllama config check` validates the file and prints the effective values, secrets redacted. An
unknown key, a wrong type or a wrong value is an error that names the file and the key. Nothing is
replaced by a default silently. In path keys, `~`, `$VAR` and `${VAR}` are expanded, and a
relative path starts at the directory of `config.toml`. A sampler flag in `extra_args` is an
error when the runtime of the profile is a router (`config check` reads its `--help` for this).
The path params of a profile
(`draft_model`, `moe_cache_profile`) are passed to the runtime as written.

## How a change applies

| Applies by | What to do |
|---|---|
| reload | `lazyllama config reload`, or SIGHUP |
| model reload | reload, then `lazyllama profile apply <id>`. On a runtime with no router this restarts the process |
| runtime restart | reload, then `lazyllama profile apply <id>` for a profile key, or `lazyllama service restart` for a runtime key. `runtime use <id>` also restarts it when the build, env, preset or command line differ |
| daemon restart | restart the daemon (`systemctl --user restart lazyllama`) |
| TUI restart | quit the TUI and open it again |
| no effect | the key is accepted, and this version does not read it |

`lazyllama status` lists under `config.pending_restart` the changed settings that a reload does
not apply. A listed profile key needs no daemon restart: `profile apply` gives it to the runtime,
and it leaves the list when the process holds the new value. With your own `router_ini` the process
holds no profile, and the entry stays ([operations](operations.md)).
Of the active runtime it names `server`, `env`, `preset_globals` and `capability_overrides`
while the process holds other values. A restart takes all four. `preset_globals` are also taken,
with no restart, when the router reads a new preset (`profile apply`, or the tuner) and confirms
it. They stay listed when the listing cannot show it: each model of it sets the changed key itself. The active runtime is the one that runs now, also after `runtime use`; before a start it is
`daemon.default_runtime`. In external mode the daemon starts no runtime, reads each runtime table
as it is now, and lists no `runtimes.*` setting. For the other runtime keys use the table.
`profile apply` and `runtime use` need managed mode: in external mode
your systemd unit sets what `llama-server` runs.

A key that is `unset` is absent from the file. In the tables, the text in brackets after `unset`
says what the program does then.

## Top level

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `schema_version` | integer | `2` | `2` | daemon restart | Selects this schema. A v2 file must say `2` |
| `remote` | table | empty | no keys | no effect | Reserved for remote access. Any key in it is an error |
| `scheduler` | table | empty | no keys | no effect | Reserved for the scheduler. Any key in it is an error |
| `telemetry` | table | empty | no keys | no effect | Reserved for telemetry. Any key in it is an error |

## `[daemon]`

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `daemon.port` | integer | `8765` | 1 to 65535, not `upstream.port` | daemon restart | LazyLlama's own loopback port |
| `daemon.default_runtime` | string | unset (the only runtime, when there is one) | a runtime ID | daemon restart | The runtime that the daemon starts |
| `daemon.fallback_profile` | string | unset | a profile ID | reload | Used by `runtime validate` and `status`. In `runtime validate` it is tried after the resident profile and the candidate's own profiles. `status` warns while the profile is not marked stable, which only a completed validation workload on that profile sets. `runtime validate` does not set it, and this version cannot set it yet, so no action is needed. Nothing else reads it |
| `daemon.preload_profile` | string | unset (no preload) | a profile ID | daemon restart | Loaded once the runtime is healthy. On a default runtime with no router it is the profile that the daemon starts the runtime with (see `docs/operations.md`) |
| `daemon.runtime_process_mode` | string | unset (`managed` with a default runtime, else `external`) | `external`, `managed` | daemon restart | Who starts `llama-server`: the daemon, or your systemd unit. `managed` without a default runtime is an error |
| `daemon.service_name` | string | unset (`llama-router`) | a systemd unit name | daemon restart | The unit of external mode. `--service-name` overrides it |
| `daemon.max_body_bytes` | integer | `33554432` | 0 or more | daemon restart | Largest request body |
| `daemon.allow_query_token` | boolean | `false` | `true`, `false` | daemon restart | Accept `?token=` on `GET /v1/ensure/stream` only |
| `daemon.timeouts.connect_ms` | integer | `5000` | 0 or more | daemon restart | Time to connect to the runtime |
| `daemon.timeouts.first_byte_ms` | integer | `600000` | 0 or more | daemon restart | Time until the runtime starts its answer |
| `daemon.timeouts.idle_ms` | integer | `120000` | 0 or more | daemon restart | Longest gap between two chunks of an answer |
| `daemon.process.term_grace_ms` | integer | `5000` | 0 or more | daemon restart | Wait between SIGTERM and SIGKILL |

## Diagnostics

An invalid file names the file, the line, the column, the key, what was expected and what was
found (`profiles.qwen36.ctx_size: expected integer >= 0, found string "32768k"`). The value is
not shown, only its type, where it can be a secret:

- in `extra_args`, `env`, `process_env`, `preset_globals` and `[security]`;
- under a key with a credential name (a key, token or secret setting);
- when the value itself has the form of a credential: a URL with a user part or a `token=` or
  `key=` query value, `user:password@host`, an `Authorization` or `Bearer` line, or a credential
  flag with its value.

An unknown key of a profile gives only the type, with the known key that is near. A line of the
router INI that cannot be read is named by its number. A syntax error shows no source line. An error in a file of `profiles/` names no line.
`config check` prints the value after an `extra_args` flag only when the runtime's help or
LazyLlama knows the flag.

## `[security]` and `[[security.keys]]`

A secret is never written in the file. Name an environment variable (`env`) or a private file
(`file`: a regular file, no group or other permission, owned by the daemon's user).

This also holds for the tables that reach a runtime:
`profiles.<id>.extra_args` and `.process_env`, `runtimes.<id>.env` and `.preset_globals`, and
`helpers.<id>.process_env`. A literal value there makes the config invalid (`CONFIG_INVALID`):
of a credential option in any spelling (`--api-key`, `--hf-token`, `-hft`), of a variable or a
preset key with a credential word in its name (a word that, without digits behind it, ends in
`key`, `token`, `secret`, `password`, `passwd`, `bearer` or `authorization`, or contains
`secretkey`: `HF_TOKEN`, `LLAMA_API_KEY`, `TS_AUTHKEY`, `API_KEY2`; a number under a plural
name such as `MAX_TOKENS` or `n-tokens` is a count), a
URL with a user part or with a `token=` or `key=` query value, `user:password@host` of a proxy,
or a header with `Authorization` or `Bearer`. A file or a directory can be named
(`--api-key-file`, `--ssl-key-file`, `*_FILE`, `*_PATH`, `*_DIR`), and an empty value or a switch is
no secret. A number is one: a key can be made of digits. LazyLlama gives the runtime its own
API key. There is no key for a reference to a variable or a file for the other values: a
runtime cannot get such a value through LazyLlama at this time.


| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `security.require_auth` | boolean | `true` | `true`, `false` | reload | `true`: a protected route needs a valid credential. `false`: with no key and no control token, the `/v1` routes are open on loopback. Admin routes always need admin rights |
| `security.control_token_env` | string | unset | a variable name; not with `control_token_file` | daemon restart | A bearer token for protected `/v1` routes. It gives no admin rights |
| `security.control_token_file` | path | unset | a private file; not with `control_token_env` | daemon restart | The same, from a file |
| `security.client_key_env` | string | unset | a variable name | TUI restart | The bearer that the TUI sends on its own proxy calls |
| `security.keys[].label` | string | required | not empty, unique | reload | Names the client in the log |
| `security.keys[].scope` | string | required | `inference`, `admin` | reload | `admin` also opens the admin routes |
| `security.keys[].env` | string | unset | exactly one of `env`, `file` | reload | Variable that holds the secret |
| `security.keys[].file` | path | unset | exactly one of `env`, `file` | reload | Private file that holds the secret |

## `[storage]`, `[upstream]`, `[oracle]`

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `storage.data_dir` | path | unset (`$XDG_STATE_HOME/lazyllama`, else `~/.local/state/lazyllama`) | a directory | reload | Validation records go to `validation/` in it, crash dumps to `crash/` |
| `upstream.port` | integer | `8080` | 1 to 65535, not `daemon.port` | daemon restart | The runtime's loopback port. `--port` overrides it |
| `upstream.api_key_env` | string | unset | a variable name; not with `upstream.api_key_file` | daemon restart | External mode: the `--api-key` of your router. The daemon reads it at its start and sends it on every router call. In managed mode the daemon makes its own key and does not read this |
| `upstream.api_key_file` | path | unset | a private file; not with `upstream.api_key_env` | daemon restart | The same, from a file |
| `oracle.reserve_vram_gb` | number | unset (0.8) | 0 or more | daemon restart | VRAM that the memory oracle keeps free |
| `oracle.reserve_ram_gb` | number | unset (1.0) | 0 or more | daemon restart | RAM that the memory oracle keeps free |

## `[runtimes.<id>]`

One llama.cpp build. See [runtimes](runtimes.md) for channels, validation and promotion. A change
to a runtime that does not run applies when you switch to it. In managed mode a new
`[runtimes.<id>]` table needs a daemon restart, and `pending_restart` lists it as
`runtimes.<id>`. In external mode a reload adds it.

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `runtimes.<id>.type` | string | required | `llama.cpp` | runtime restart | The kind of runtime |
| `runtimes.<id>.server` | path | required | an executable | runtime restart | `llama-server` |
| `runtimes.<id>.bench` | path | unset | a path | no effect | `llama-bench`. The benchmark commands are not built yet. Promotion copies it |
| `runtimes.<id>.moe_trace` | path | unset | a path | runtime restart | `llama-moe-trace`. An executable here gives the `moe_trace` capability |
| `runtimes.<id>.root` | path | unset | a source tree | runtime restart | The fingerprint reads commit and branch from it |
| `runtimes.<id>.branch` | string | unset | any | runtime restart | Branch shown when the tree gives none |
| `runtimes.<id>.repository` | string | unset | any | runtime restart | Repository shown in the fingerprint |
| `runtimes.<id>.env` | table of strings | empty | any variables | runtime restart | Added to the runtime's environment |
| `runtimes.<id>.capability_overrides` | table of booleans | empty | capability names, below | runtime restart | Sets a capability by hand, recorded as `override` |
| `runtimes.<id>.channel` | string | `stable` | `stable`, `testing` | no effect | A label for you. No behavior depends on it |
| `runtimes.<id>.preset_globals` | table of strings | empty | keys that the help lists (long, short or env name), or `load-on-startup`, `stop-timeout`; no sampler key | runtime restart | The `[*]` section of the generated router preset. A model section wins. Another key stops the start with its name |
| `runtimes.<id>.previous.server` | path | required | an executable | no effect | The build that the last promotion replaced, for a rollback by hand |
| `runtimes.<id>.previous.bench` | path | unset | a path | no effect | As above |
| `runtimes.<id>.previous.moe_trace` | path | unset | a path | no effect | As above |
| `runtimes.<id>.previous.root` | path | unset | a path | no effect | As above |
| `runtimes.<id>.previous.branch` | string | unset | any | no effect | As above |
| `runtimes.<id>.previous.repository` | string | unset | any | no effect | As above |
| `runtimes.<id>.previous.capability_overrides` | table of booleans | empty | capability names | no effect | As above |

The `previous` table is optional. When it is there, it needs `server`.

The capability names are `native_router`, `no_autoload`, `model_load_api`, `metrics`, `cpu_moe`,
`override_tensor`, `jinja`, `draft_model`, `alias`, `api_key`, `moe_cache`, `moe_cache_profile`,
`moe_trace`, `mtp`, `async_cpu_split`, `turboquant_kv`, `host_register_env`,
`expert_prefetch_env`, `embedding`, `rerank`. An override states what you know about your build.
LazyLlama does not check it.

The runtime's environment is only `PATH`, `HOME`, `LANG`, `LC_*` and `TZ` from the daemon, then
the runtime's `env`, then the profile's `process_env`. A later value wins.

## `[profiles.<id>]`

A profile is a `[profiles.<id>]` table in `config.toml`, or a file `profiles/<id>.toml` beside it
that holds the same keys without the table header. An ID matches
`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$` and is unique among profiles and helpers, ignoring case. A
client's `model` is the profile ID. Examples are in `examples/profiles/`.

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `profiles.<id>.runtime` | string | required | a runtime ID | runtime restart | The build that runs the profile |
| `profiles.<id>.model` | path | required | a GGUF file | model reload | The model. A reload updates availability; the loaded model changes at apply |
| `profiles.<id>.serve` | boolean | `true` | `true`, `false` | reload | `false`: not listed in `/v1/models`, and a request for it gets 404 |
| `profiles.<id>.description` | string | unset | any | reload | Shown by `profile show` |
| `profiles.<id>.tags` | string array | empty | any | no effect | Your labels |
| `profiles.<id>.est_vram_gb` | number | unset | a number of 0 or more | reload | With `est_ram_gb`, replaces the oracle's estimate from the file name. One of the two alone does nothing. The estimate from the name counts the whole file as VRAM and does not know `n_cpu_moe`: until the estimate of a later version, a model with experts on the CPU needs both keys, measured for your values |
| `profiles.<id>.est_ram_gb` | number | unset | a number of 0 or more | reload | As above |
| `profiles.<id>.extra_args` | string array | empty | flags the runtime's help lists, not a flag of a param below | model reload | Passed on as written. In router mode no sampler flag. A credential flag (its name holds `key`, `token`, `secret`, `password` or `bearer`, or it is another spelling of such a flag, for example `-hft` for `--hf-token`) has its value hidden in `profile show`, `config check`, validation records and the log. The flag and its value are two entries (or `flag=value`): an entry with white space in which any word is a credential flag is refused, and only that flag is named. A value with no flag before it is named by its place in the list. `profile show` and `config check` print only the plain flags of a list that is refused. A refused entry is never repeated as written: it is named by its flag when the help lists that name, else by its place in the list, with the listed flag that is close. A literal credential makes the config invalid (see Secrets) |
| `profiles.<id>.process_env` | table of strings | empty | any variables | runtime restart | Added to the environment. It wins over `env` and over the env params |

### Profile params

A param that is `unset` writes no flag, and the runtime's own default applies. A flag is written
with the spelling that the runtime's `--help` lists. A param that needs a capability is refused on
a runtime that does not have it, and so is a flag that the help does not list: the runtime is then
not started, and the error names every such param (`RUNTIME_CAPABILITY_MISSING`).

Where the help lists the values of an option (`allowed values: a, b`, `[a|b]` or `{a,b}`),
another value is refused in the same way, for a typed param, a flag in `extra_args` and a key of
`preset_globals`. The error gives the list. Where the list holds `on` and `off`, `true`, `false`,
`1`, `0`, `enabled` and `disabled` are taken too, as llama.cpp reads them. A value of an option
that takes a comma-separated list is judged part by part. An option whose help gives no list is
not judged.

A `LLAMA_ARG_*` variable of a runtime's `env` or a profile's or helper's `process_env` that the
help names for an option is judged like the flag of that option: a value that the help does not
list refuses the start and `runtime validate`, and names the variable, not the value. An env
variable of another name is not judged (except for the `turbo*` types below).

A `LLAMA_ARG_*` variable of a runtime's `env` or a profile's `process_env` that the help lists
for no option is passed on, and the daemon log has one `ENV:` warning at each start of that
runtime, the scratch start of `runtime validate` included. It names the variable and the runtime, never the value.

A switch whose `false` writes no flag (`mlock`, `no_mmap`, `jinja`, `cont_batching`, `ctx_shift`)
cannot turn off a feature that the runtime has on by default. The tuner cannot turn these off.

A `turbo*` KV type needs `turboquant_kv` however it reaches the runtime: the two typed params,
the draft KV type flags in `extra_args`, the runtime's `preset_globals` (router mode), and the
`LLAMA_ARG_*` env of the runtime or the profile. The help of the runtime must list the value for
that option. An override of `turboquant_kv` to `true` stands for the `turbo*` values that the
help does not list, and an override of `mtp` for `--spec-type draft-mtp`. An override does not
switch off the check of any other value by the help's list. The refusal is
`RUNTIME_CAPABILITY_MISSING`, before a process starts or stops.

| Key | Type | Default | Allowed | Applies by | Flag and meaning |
|---|---|---|---|---|---|
| `profiles.<id>.ctx_size` | integer | unset | `0` or more | model reload | `--ctx-size`: context size |
| `profiles.<id>.ngl` | integer | unset | `-1` (the runtime's auto) or more | model reload | `--n-gpu-layers`: layers on the GPU |
| `profiles.<id>.n_cpu_moe` | integer | unset | `0` or more | model reload | `--n-cpu-moe`: MoE layers whose experts stay on the CPU. Needs `cpu_moe`. The oracle's estimate does not know it: give `est_vram_gb` and `est_ram_gb` too |
| `profiles.<id>.override_tensor` | string array | unset | patterns as the runtime's help says | model reload | `--override-tensor`: where named tensors go. Needs `override_tensor` |
| `profiles.<id>.batch` | integer | unset | `0` or more | model reload | `--batch-size` |
| `profiles.<id>.ubatch` | integer | unset | `0` or more | model reload | `--ubatch-size` |
| `profiles.<id>.threads` | integer | unset | `-1` (auto) or more | model reload | `--threads` |
| `profiles.<id>.threads_batch` | integer | unset | `-1` (auto) or more | model reload | `--threads-batch` |
| `profiles.<id>.parallel` | integer | unset | `-1` (auto) or more | model reload | `--parallel`: request slots |
| `profiles.<id>.flash_attention` | string | unset | a value of the help, such as `on`, `off`, `auto` | model reload | `--flash-attn`. A boolean is refused |
| `profiles.<id>.cache_type_k` | string | unset | a value of the help | model reload | `--cache-type-k`: KV type of the keys. A `turbo*` type needs `turboquant_kv` |
| `profiles.<id>.cache_type_v` | string | unset | a value of the help | model reload | `--cache-type-v`: KV type of the values. A `turbo*` type needs `turboquant_kv` |
| `profiles.<id>.mlock` | boolean | unset | `true`, `false` | model reload | `--mlock` when `true` |
| `profiles.<id>.no_mmap` | boolean | unset | `true`, `false` | model reload | `--no-mmap` when `true` |
| `profiles.<id>.jinja` | boolean | unset | `true`, `false` | model reload | `--jinja` when `true`. Needs `jinja` |
| `profiles.<id>.cont_batching` | boolean | unset | `true`, `false` | model reload | `--cont-batching` when `true` |
| `profiles.<id>.ctx_shift` | boolean | unset | `true`, `false` | model reload | `--context-shift` when `true` |
| `profiles.<id>.rope_freq_base` | number | unset | a number | model reload | `--rope-freq-base` |
| `profiles.<id>.rope_freq_scale` | number | unset | a number | model reload | `--rope-freq-scale` |
| `profiles.<id>.draft_model` | path | unset | a GGUF file | model reload | `--model-draft`: draft model. Needs `draft_model` |
| `profiles.<id>.draft_max` | integer | unset | `0` or more | model reload | `--draft-max`. Needs `draft_model` |
| `profiles.<id>.draft_min` | integer | unset | `0` or more | model reload | `--draft-min`. Needs `draft_model` |
| `profiles.<id>.spec_type` | string | unset | a value of the help | model reload | `--spec-type`: speculative decoding. Needs `mtp` |
| `profiles.<id>.moe_cache_capacity` | integer | unset | `0` or more | model reload | `--moe-cache-slots` (experts per layer) or `--moe-cache` (MiB), by the variant of `moe_cache`, which it needs. With the capability from an override the variant is not known, and the profile is refused |
| `profiles.<id>.moe_cache_profile` | path | unset | a file | model reload | `--moe-cache-profile`. Needs `moe_cache_profile` |
| `profiles.<id>.async_cpu` | boolean | unset | `true`, `false` | model reload | `false` writes `--no-sched-async-cpu`; `true` writes nothing. Needs `async_cpu_split` |
| `profiles.<id>.host_register` | boolean | unset | `true`, `false` | runtime restart | `GGML_CUDA_REGISTER_HOST` is set to 1 when `true`. Needs `host_register_env` |
| `profiles.<id>.expert_prefetch` | boolean | unset | `true`, `false` | runtime restart | `GGML_SCHED_PREFETCH_EXPERTS` is set to 1 when `true`. Needs `expert_prefetch_env` |

The probe reads `moe_cache`, `moe_cache_profile`, `mtp`, `async_cpu_split` and
`turboquant_kv` from `--help`, see [runtimes](runtimes.md#capabilities).

## `[helpers.<id>]`

A helper is an embedding or rerank model that runs on the CPU beside the chat model ([what that
means on a non-CUDA build](runtimes.md#helpers)). In managed
mode the daemon starts each helper at its own start; [runtimes](runtimes.md#helpers) says how.
`POST /v1/embeddings` and `POST /v1/rerank` send a request to the helper that its `model` names
([helper routes](runtimes.md#helper-routes)). In external
mode no helper is started, and `lazyllama status` lists each one as `unavailable`.

The daemon reads a helper once, at its start: a reload lists each changed, new or removed helper
under `config.pending_restart` and applies none of them.

| Key | Type | Default | Allowed | Applies by | Meaning |
|---|---|---|---|---|---|
| `helpers.<id>.role` | string | required | `embedding`, `rerank` | daemon restart | What the helper does |
| `helpers.<id>.runtime` | string | required | a runtime ID | daemon restart | The build that runs it |
| `helpers.<id>.model` | path | required | a GGUF file | daemon restart | Its model. A missing file is not an error |
| `helpers.<id>.port` | integer | required | 1 to 65535, not another helper's, `daemon.port` or `upstream.port` | daemon restart | Its loopback port |
| `helpers.<id>.threads` | integer | unset | 0 or more | daemon restart | CPU threads |
| `helpers.<id>.ctx_size` | integer | unset | 0 or more | daemon restart | Context size |
| `helpers.<id>.process_env` | table of strings | empty | any variables | daemon restart | Added to the helper's environment. An entry that would show a GPU, offload to one or make a router is refused |
