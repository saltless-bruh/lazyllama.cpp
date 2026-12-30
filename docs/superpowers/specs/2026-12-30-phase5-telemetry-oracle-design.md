# Phase 5 — Telemetry v2 and Oracle v2: Implementation Design

> **Spec:** `lazyllama-vnext` r2.15 + CR-26…CR-31 (proposed with this document) · **Phase:** P5 (T5.0–T5.13) · **Gate:** G5
> **Status:** DRAFT, waits for the operator's approval · **Date:** 2026-12-30
> **Approach (operator, 2026-12-30):** a shortage of RAM for memory-mapped weights is a warning, not a refusal; a new command `profile validate <id>` runs the stability test.

This document says *how* P5 meets its requirements. Where it and `requirements.md` disagree, the spec wins. Each place where P5 needs other spec text has a change request (§13); nothing under a CR is built before its approval.

---

## 1. Intent

Today the oracle guesses from the file name and compares with the *total* memory of the card. It does not see other GPU programs (BD-13), and it starts `nvidia-smi` for each decision (BD-20). After P5:

- A decision uses what is measured at that moment, with the runtime's own memory separated from all other memory.
- A configuration that ran once is predicted from its own measured peak.
- Each decision says how sure it is, and why it refused.
- "Loaded" and "stable" are different facts (INV-05).

The operator's use: LazyLlama serves a coding agent on a desktop PC with one 12 GB card, a browser and other programs. A wrong admission ends in an out-of-memory error during work. A wrong refusal blocks a model that works. Both are failures.

## 2. Goals, non-goals, anti-goals

**Goals:** every AC first due in P5 (`spec_lint.py --list-phase P5`, 26 requirements), the P5 share of PROC-007, PROF-009, RT-007, TUI-003, PRX-015; G5 rows 1–4 green; D1 and D2 ready for the operator.

**Not in P5:** leases, queue, and an answer other than 502 for a second model during work (P6); benchmark tables and full crash records (P7); capacity tuner and sweeps (P8); the seven `pub use` shims, an "off" for `jinja`/`cont_batching`/`ctx_shift`, and a secret reference for `HF_TOKEN` (no P5 task owns them).

**Anti-goals:**
- a number shown as measured that was not measured (INV-18);
- a model-architecture name in the estimator (INV-11, NG-07);
- a refusal without the numbers behind it;
- a telemetry call that loads a model, wakes it, or blocks a request;
- a test that reads the real GPU.

## 3. Evidence from the reference host (2026-12-30, read only)

| Fact | Value | Use |
|---|---|---|
| `nvidia-smi` used / NVML v1 `used` / NVML v2 `reserved` | 9 766 / 10 127 / 360 MiB | `nvidia-smi` hides 360 MiB that no program can get (§5.2) |
| Runtime tree, NVML per process (`A_FOCUS`, 131 072 tokens) | 8 966 MiB | all GPU memory is in the router's child process |
| Same model from GGUF: GPU weights + KV | 8 055 MiB | remainder 911 MiB = overhead (§8.3) |
| KV for 131 072 tokens, 4 slots | 2 176 MiB | the context is the total for all slots, not per slot (CR-29) |
| Runtime tree RssAnon / RssFile / RssShmem | 6 974 / 845 / 221 MiB (child) | the prompt cache in RAM is anonymous memory |
| `B` (35B MoE, experts on the CPU): CPU weights | 19 641 MiB | above the literal RAM limit of about 16 100 MiB, but `B` loaded and answered the same evening (CR-26) |
| Captures of `/metrics` and `/slots` in the repo | HTTP 400 bodies only | T5.3 needs new `[HW]` captures |

The estimate was compared with one real load only. T5.13 measures the accuracy.

**OpenCode test of the same day:**

| # | Finding | In P5 |
|---|---|---|
| F1 | All slots share one context. Two requests of 36 887 + 30 055 tokens exceed 65 536; all running requests then fail and the client retries without end | shown, with a warning (§6, CR-30) |
| F2 | A second model during work gives 502 "model limit reached" | no, P6 |
| F3 | llama.cpp works on after a client leaves during prompt reading or a non-streamed answer (9 s to more than 25 s) | shown as busy slots (§6); the cause is upstream |
| F4 | The 502 text is generic | no, P6 |

## 4. Architecture

```
 NVML (dlopen) ─┐ fallback
 nvidia-smi ────┼─▶ GpuProvider ───┐
 replay:<file> ─┘                  │
 /proc ──────────▶ SystemProvider ─┼─▶ telemetry::Manager ──▶ watch<Snapshot> ─▶ status · TUI · peak windows
 runtime /slots ─▶ RuntimeMetrics ─┘        │                                              │
                                            └─ sample_now() ─┐                             ▼
                                                             ▼                    observations (peaks)
 profile ─▶ resolved args ─▶ config_hash ─▶ predict ──▶ admission (pure) ─▶ decision       │
                 ▲                            ▲  tiers        │                            ▼
        model hash cache ◀── storage/db ──────┴───────────────┴── store: observed · failures · decisions
```

One place measures; one pure function decides. Approaches considered:

| Approach | Result |
|---|---|
| **One telemetry manager; the oracle asks it for a fresh sample** (chosen) | one truth for status, TUI and oracle; decision logic testable without I/O |
| Extend the present functions | a subprocess for each decision stays, against TEL-003; two different numbers for one fact |
| The oracle uses the last periodic sample only | up to `proc_ms` old at swap time, against ORC-010 |

### 4.1 Modules

| Path | Task | Content |
|---|---|---|
| `src/telemetry/mod.rs` | T5.1 | `Manager`, `Snapshot`, provider traits, cadences |
| `src/telemetry/{nvml,nvidia_smi,replay,gpu,system}.rs` | T5.1 | providers and their sample types; `hw_poller.rs` is replaced |
| `src/telemetry/attribution.rs` | T5.2 | split of GPU memory: runtime tree, helpers, external |
| `src/telemetry/llama_metrics.rs` | T5.3 | parsers for `/metrics` and `/slots` |
| `src/telemetry/windows.rs` | T5.7 | peak windows |
| `src/storage/db.rs`, `src/storage/migrations/` | T5.4 | SQLite worker thread and migrations |
| `src/storage/{model_hashes,observed,decisions}.rs` | T5.5, T5.7, T5.11 | the queries of each table (all persistence stays in `src/storage/`) |
| `src/model/hash_cache.rs` | T5.5 | background hashing |
| `src/model/config_hash.rs` | T5.6 | canonical JSON and SHA-256 |
| `src/model/{gguf,estimate}.rs` | T5.8 | GGUF header parser; estimator |
| `src/model/oracle/{mod,predict,admission,heuristic}.rs` | T5.9, T5.10 | replaces `oracle.rs`; properties in `oracle::prop` (gate row 3) |
| `src/runtime/profile_validation.rs` | T5.7 | the stability test sequence |

Crates (all inside REQ-ARCH-008): `nvml-wrapper` (MIT/Apache-2.0, loads the library at run time), `rusqlite` with `bundled` (MIT, DEC-09). The migration runner is our own code: a small function over `PRAGMA user_version` is less than a second dependency.

## 5. Telemetry

### 5.1 Providers and cadences (T5.1)

- `telemetry.gpu_provider = "auto"` (default) `| "nvml" | "nvidia-smi" | "replay:<file>"`; `gpu_ms`, `cpu_ms`, `ram_ms`, `proc_ms` with the §6 defaults. All need a daemon restart.
- `auto`: NVML → `nvidia-smi` → `unavailable` with a reason. The daemon keeps running (TEL-002).
- The environment variable `LAZYLLAMA_GPU_PROVIDER` has priority over the config key. Reason: today the test rigs give a fake `nvidia-smi` on `PATH`; with NVML first, the same tests would read the real card. The rigs set this variable in one place, also for v1 configs. `tests/acceptance/harness.rs` is protected, so its change is part of T5.0 and of the operator's approval there.
- NVML calls run on a blocking thread. An error that means "driver gone" (update, suspend) drops the handle; the next sample opens it again. While NVML fails, `nvidia-smi` serves the samples and one event reports the change in each direction (ERR-005).
- While NVML is active, no periodic subprocess starts (TEL-003). A test counts the starts of the fake tool.
- Extended values (power, temperature, clocks, fan, memory controller, PCIe) are `Option` each (TEL-009).

### 5.2 What "used" means

`used_vram` always includes the driver's reserved memory: NVML v1 `used`, or `memory.used + memory.reserved` from `nvidia-smi`. A driver whose `nvidia-smi` has no `memory.reserved` gives `used` alone, and the sample carries that note. The formula of ORC-005/AC1 stays unchanged.

### 5.3 Replay provider

The file is JSON Lines, one sample per line:

```json
{"total_mb":12288,"used_mb":3000,"util_pct":0,"processes":[{"pid":"runtime","used_mb":2500},{"pid":4711,"name":"blender","used_mb":300}]}
```

- Lines are served in order, one for each GPU sample. The last line stays. If the file changes (inode, size or mtime), the provider starts again at its first line. `sample_now()` serves the current line and does not advance.
- `"pid":"runtime"` means the root of the main runtime tree, because a recording cannot know a future PID. With no runtime process, that entry counts as external.
- Without `processes`, attribution is `unknown`. A bad line is an error event and gives `unavailable`, never an old value.
- The status shows `gpu_provider: "replay"`, so a replay is never taken for a real card.

### 5.4 Attribution (T5.2)

- Compute and graphics process lists of NVML are merged by PID (one process can be in both; it counts once). `nvidia-smi` gives compute processes only; the rest of `used` is still external by subtraction.
- Runtime tree: the managed child and its descendants, by PID and start time. External mode: the PIDs of the unit's cgroup.
- `external = used − runtime_tree`. Helpers are not in the runtime tree, so a helper with VRAM is external and gives an anomaly log (ORC-016/AC2).
- Per-process value missing for a tree PID → attribution `unknown` → all used VRAM is external, and the decision carries `confidence_low: ["attribution_unknown"]` (§8.4).

## 6. Runtime metrics and shared context (T5.3, CR-30)

- The daemon starts the main runtime with `--metrics` when the capability is present. `/slots` is on by default.
- Requests go to `/slots?model=<id>&autoload=false` and `/metrics?model=<id>&autoload=false`. The router source of build 27c54b4bb refuses a model that is not running instead of loading it when `autoload` is false.
- Polling runs only while LazyLlama has an active request or the last answer had a busy slot, at `proc_ms`, with `timeouts.health_probe_ms`. An idle runtime is not touched. A missed answer gives `null` with a reason.
- Only counts are kept: slot count, busy slots, context per slot, tokens per slot. Request parameters in the answer are dropped at once and never logged.
- The context is shared when more than one slot reports the full context size of the profile. Then `context_used` is the sum over *busy* slots. Idle slots hold cached tokens; they are shown separately and never cause the warning.
- `/v1/status` gets `runtime_load {slots_total, slots_busy, context_total, context_used, context_cached_idle, context_shared}`. F1 shows one line, for example `slots 2/4 busy · context 66 900 of 131 072 (shared)`. At `telemetry.context_warn_pct` (90) the line is a warning, and one log line is written each time the limit is crossed.
- Finding F3: with no active request and a busy slot, F1 shows `runtime still works on a request whose client left`.

## 7. Storage and identity

### 7.1 SQLite (T5.4)

- `<storage.data_dir, else state dir>/lazyllama.db`, mode 0600, WAL. One thread owns the connection; callers send it closures and await the answer.
- Files `V<task>__<name>.sql` are found at build time by a `build.rs` that lists the directory, so no shared list exists. Each runs in one transaction; the version is stored in `user_version`.
- A database that cannot be opened, or that a newer LazyLlama wrote, is never deleted or changed. The daemon runs without history: status names the reason, predictions start at `GGUF_ESTIMATE`, nothing is stored, and `profile validate` refuses to start.
- P5 creates the tables that P5 uses: `runtime`, `model`, `profile` (V0504), `model_hash_cache` (V0505), `observed_memory` (V0507), `oracle_decision` (V0511), `oracle_failure` (V0512). T7.1 creates the others of Appendix F (CR-31). P4 validation records stay JSON files.

### 7.2 Model hash (T5.5)

- Key (path, size, mtime_ns, inode). One file at a time: first the resident model, then served profiles, then helpers.
- Hashing pauses while a main-runtime request is active. After each block it tells the kernel to drop the pages it read (`posix_fadvise`), so a 21 GB file does not push the running model's weights out of RAM. Pages that a process maps stay.
- Progress is in status and on F3 (`hashing 43 %`). A file whose key changes during the hash is hashed again.
- While the hash is pending, `config_hash` is `null` with a reason and the profile works with a lower tier. A peak measured in that time waits in memory and is stored when the hash is ready.

### 7.3 Configuration hash (T5.6, CR-29)

SHA-256 over canonical JSON of:
1. model file hash (and the draft model's hash, if any);
2. hash of the server binary and its libraries, and the capability set;
3. each memory-relevant registry param after the merge with `preset_globals`, normalized by its type;
4. `extra_args` in order, and the env that the config sets (`runtime.env`, `process_env`).

Item 4 is there because an untyped argument such as `--cache-ram` changes memory use too. A harmless extra argument then only costs one new observation. The inherited part of the environment (`PATH`, `HOME`) is not in the hash. `threads` and other params without the memory flag are not either. The model hash also enters `ResolvedProfile` and `resolved_hash` (PROF-009, CR-25).

## 8. Prediction (T5.8, T5.9)

### 8.1 Tiers

| Tier | Applies when | VRAM / RAM |
|---|---|---|
| `EXACT_OBSERVED` | an observation with this config hash exists | its peaks |
| `INTERPOLATED` | two observations equal in everything except one numeric memory param, target between them | linear between the nearest two |
| `GGUF_ESTIMATE` | the layout of the file is recognized | §8.3 |
| `HEURISTIC` | `est_vram_gb`/`est_ram_gb` are set, or the name can be parsed | the P0-pinned function, unchanged |
| `UNKNOWN` | nothing above | none → refused unless forced |

`parse_params_b(...).unwrap_or(8.0)` stays in the pinned function, but the tier is `HEURISTIC` only when a parameter count was really found or both `est_*` values are set; else `UNKNOWN`. Interpolation with one varying param is stricter than ORC-001/AC2 requires and has no ambiguous case. An operator's `est_*` value no longer wins over the file's metadata; `config check` and `docs/configuration.md` say so.

### 8.2 Observed values (T5.7)

A window records the maximum sample at GPU cadence; a shorter peak can be missed, and `docs/operations.md` says so (TEL-008).

| Window | Stored as |
|---|---|
| model load, from the start of the load to the end of the warm-up | `startup_*` |
| the longest prompt step of a validation | `context_vram_mb`, `null` before a validation |
| each request; each benchmark run (type ready, used in P7) | raises `peak_*` |

RAM is stored in two parts: `peak_ram_mb` (all resident memory, Appendix F) and `peak_ram_fixed_mb` (RssAnon + RssShmem). No observation is stored when attribution is `unknown` or the runtime tree changed in the window. Each row has the INV-14 identity (fingerprint, model hash, resolved profile, hardware and driver), all NOT NULL.

A profile without `ngl` lets llama.cpp choose the placement by free memory (`--fit`, on by default). Its observation is used like any other, but the decision has the note `placement chosen by the runtime; set ngl for a repeatable prediction`.

### 8.3 GGUF estimate

- The parser reads the header, metadata and tensor table only, with limits on counts and lengths. The file is untrusted input: a wrong length gives "not estimable", never a panic or a large allocation. Split files are summed; a missing part → not estimable.
- **Layout by shape, not by name.** A layer with separate `attn_k`/`attn_v` tensors (or a combined `attn_qkv` and no `ssm_*` tensor) has KV. A layer with `ssm_*` tensors and no `attn_k` has recurrent state. Both real models here are of this mixed kind: 8 of 32 and 10 of 40 layers have KV. A layer that fits neither rule, missing head counts, or a sliding-window key → not estimable. No architecture name is in the code.
- **Weights:** by the tensor sizes. GPU: layers inside `ngl`, minus `n_cpu_moe` and `override_tensor` matches (rules in order, first match wins). Token embedding: CPU; a model without an output tensor counts it on the GPU too.
- **KV:** context total × layers with KV × (K + V row size of the cache type). The total is not multiplied by `parallel` (§3, CR-29), except with a per-slot context option.
- **MoE cache:** the capability variant gives the unit: slots = experts per MoE layer, or MiB. Unit not confirmed by the capability evidence → not estimable.
- **Overhead:** median of (observed − weights − KV) for the same architecture string and runtime build; before the first observation `oracle.overhead_vram_mb` = 1 024 (CR-29). The architecture string is a data key read from the file, not a literal. The overhead contains compute buffers and recurrent state.
- **RAM:** CPU weights, marked *mapped* or *fixed*. They are fixed with `no_mmap`, `mlock`, `host_register`, or a load option in `extra_args` other than `auto`/`mmap`. A prompt cache counts only when `cache-ram` is set; otherwise the note says that the runtime's default can add RAM later.

### 8.4 Low confidence, and settings that LazyLlama does not own

- `confidence` is the tier. `confidence_low` is a list of reasons beside it, empty when there is none: `attribution_unknown` (TEL-006/AC2), `helper_unmeasured` (ORC-016/AC1), `settings_not_owned`. F3 and the CLI then show, for example, `GGUF_ESTIMATE (low)`. The marker does not change the risk, which only follows the headroom bands and the rule of §9.1, and it never refuses by itself.
- **`router_ini` in charge, or external mode:** the running settings come from a file or a unit that LazyLlama does not control, and the binary can be another one. A hash of the TOML profile could then serve a wrong peak as `EXACT_OBSERVED`. So `config_hash` is `null` with a reason, nothing is observed, no failure mark is set, and the tier is `HEURISTIC` or `UNKNOWN` with `settings_not_owned` (CR-29). `config migrate` removes the limit. The live config is v2, managed, without `router_ini`, so the reference host is not affected.
- **Unset values:** without `ngl`, the estimate places all layers on the GPU; without `ctx_size`, it uses the context length in the file, as the runtime's help states. `--fit` could make such a profile smaller and let it load, so a refusal names the unset setting as the thing to set. The fit algorithm of llama.cpp is not copied.
- **RAM of the `HEURISTIC` tier** is mapped, except with the options that make weights fixed (§8.3). `INTERPOLATED` interpolates fixed and total RAM separately.

## 9. Admission (T5.10, T5.12)

### 9.1 Formula

```
allocatable_vram = total − (used − runtime_tree) − reserve_vram
allocatable_ram  = MemAvailable + runtime_tree(RssAnon + RssShmem) − reserve_ram

VRAM need     > allocatable_vram                      ─▶ refuse
fixed RAM     > allocatable_ram                       ─▶ refuse
fixed + mapped RAM > allocatable_ram                  ─▶ admit, risk HIGH, warning "mapped_weights_exceed_ram"
otherwise     risk = worse of the VRAM and RAM headroom bands (§6)
```

- The third line is the operator's decision (CR-26). Linux can drop mapped weights and read them again, so the model becomes slow but does not normally end. The warning says that.
- RssShmem of the outgoing runtime is freed too, and `MemAvailable` does not contain it.
- A running helper is already missing from `MemAvailable`. Only the part that it has not used yet is subtracted: `max(0, estimate − RSS)` for a helper that starts, 0 for one that is ready (CR-29). A helper whose RSS cannot be read counts with its full estimate and gives `helper_unmeasured`.
- `MemAvailable`, total or used VRAM not measured → refuse with the reason `telemetry_unavailable`, unless forced. **Exception:** no NVIDIA card and a profile that places nothing on a GPU → the VRAM line is skipped.
- Values are integers in MiB. Monotony (AC5) is a property over all inputs, with fixed + mapped RAM included.

### 9.2 When and where

One function, called with a fresh sample, under the ensure lock, after the drain and directly before the runtime is told to load (ORC-010). Callers: `/v1/chat/completions`, `/v1/ensure` and its stream, hot-swap, `profile apply`, `runtime use` when it loads a model, `profile validate`, `runtime validate`. A preview (`dry_run`, F3, F4) calls the same function without the lock and is marked `preview`. A profile that is already resident is not judged again.

The tuner preview now passes the edited values, so a smaller context can be admitted for a profile that is refused as written (open point of P4, task 15).

### 9.3 Refusal and force

- `ORACLE_REJECTED` (507) details: the fields of ORC-011, plus `confidence_low`, `attribution`, `warnings`, `fixed_ram_mb`, `mapped_ram_mb`. The present GB fields stay for existing clients (MIG-007). `reason` is one of `insufficient_vram`, `insufficient_ram`, `known_failed`, `unknown_prediction`, `telemetry_unavailable`.
- `force: true` on `/v1/ensure` needs admin scope; otherwise 403 `AUTH_FORBIDDEN`, also when the profile would fit. **This changes the present behavior** for a client that forces with an inference key; the changelog and `docs/upgrade.md` say so. OpenCode does not use it.
- `profile apply` and `profile validate`: `--force` keeps its meaning (cancel the active streams). A separate `--force-oracle` (`force_oracle` in the body) overrides the oracle. One word for both would let a user who only wants to end a stream also skip the memory check.
- A forced load is logged and its result is stored for the config hash (ORC-012/AC2).

### 9.4 Known failures

`GPU_OOM` = a failed load whose error has the out-of-memory text (as today), or a runtime exit or failed request with the runtime's allocation error in its log inside that window. It writes `oracle_failure` (id, config hash, time, kind, memory snapshot, last log lines with secrets removed), sets the mark and `stable = false`. "Context size has been exceeded" (F1) is not an OOM.

While the mark is set, admission refuses with `known_failed`, and the message gives the way out: `lazyllama profile validate <id> --force-oracle`. Only a completed validation clears the mark (ORC-013). If the hash is still pending, the mark waits in memory.

## 10. `profile validate <id>` (CR-27)

`POST /admin/profile/validate`, admin scope, managed mode. Same pattern as `runtime validate`: preview, statement, confirmation, `stop_mark`.

```
preview ─▶ confirm ─▶ ensure lock ─▶ drain (or --force) ─▶ oracle ─▶ load
   ─▶ warmup ─▶ 8K prompt ─▶ 32K prompt ─▶ 256 tokens ─▶ 10 s cooldown ─▶ stable = true
                 any OOM, crash, error, stop or lost client ─▶ no mark, reason shown
```

- The profile runs in the main runtime with exactly its production settings, so the config hash is the one of normal use. A scratch copy is not used: it would need the same memory a second time.
- The profile stays resident afterwards. The statement says this before the start, and also that other requests wait.
- The sequence is `tuner.validation_sequence` or `profiles.<id>.validation_sequence`, a list such as `["warmup","prompt:8192","prompt:32768","generate:256","cooldown:10"]`; the default is the §6 value.
- Prompts are neutral generated text with a unique start and with prompt caching off. The step counts only if the runtime reports at least 95 % of the target tokens.
- A prompt step that is larger than the context is cut to the context minus the answer and is recorded with its real size.
- Exit codes: 0 stable · 5 refused · 6 failed. Progress goes to stderr, and to the event stream.
- `/v1/status` and F3 show `stable`. The `fallback_warning` text (`src/daemon/reload.rs`) then names this command (REQ-PROF-008/AC2).

## 11. What the operator sees (T5.11)

```
F3 Models ─ B ─────────────────────────────────────────────
  Predicted   VRAM  3.6 GB    RAM 19.2 GB (mapped)
  Available   VRAM 10.1 GB    RAM 15.7 GB
  Headroom    VRAM +6.5 GB    RAM −3.5 GB
  Confidence  GGUF_ESTIMATE   Risk HIGH   Stable: no
  ! The weights do not all fit in free RAM. The model loads, but can be slow.
  Last load   none
```

(Illustration from §3 values; the VRAM number of `B` has not been measured.)

- `/v1/status` gets `oracle` (last decision; absent before the first) and `runtime_load`. `lazyllama status` and `profile show` print the same fields.
- Each load writes `oracle_decision`: tier, predicted and measured peaks, error %. F3 shows the last one per profile (ORC-009). The error is `(measured − predicted) / measured`, separately for VRAM and RAM.
- `/v1/status` `vram_used_gb`, `vram_total_gb`, `ram_free_gb` become `null` when not measured, instead of 0.0 (CR-28).
- Config: `oracle.reserve_vram_mb`/`reserve_ram_mb` (names of §6), `oracle.risk.low_mb`/`medium_mb`, `oracle.overhead_vram_mb`. The present `reserve_*_gb` keys stay valid; both forms of one value together → `CONFIG_INVALID`. The live config needs no change.

## 12. Tests, gate and order

- **T5.0 first**, by an independent author, red, approved by the operator. Black box with `replay:` and `fake-llama-server`: the scenario of `tasks.md`, plus CR-26 (mapped weights above the free RAM → admitted with the warning; the same profile with `no_mmap` → refused) and `force` with an inference key → 403. RAM of a CI host is not fixed, so the RAM cases use sparse synthetic GGUF files sized from the host's `MemTotal`.
- `[PROP]`: config hash (key order, every memory-relevant param), admission monotony. Fuzz-like property for the GGUF parser: any bytes → a result, no panic.
- GGUF fixtures are generated small files: dense, MoE, mixed attention, tied embedding, unknown layout, damaged lengths. Expected values are calculated by hand in the test text.
- `fake-llama-server` gets `/slots` and `/metrics` bodies from the real captures, and an OOM at a chosen validation step.
- Tests that pinned BD-13, BD-14 or BD-20 change in the task that fixes them, as MIG-002/AC3 says.
- `[HW]` for the operator or on the operator's request: captures of `/metrics` and `/slots` (T5.3), T5.13, D1.
- **Risk to check at T5.13:** RAM of a runtime with registered host memory (`host_register`), because the driver's pinned pages can be missing from Rss.

```
T5.0 ─▶ T5.1 ─▶ T5.2 ─────────────────────────┐
          └───▶ T5.3 (captures [HW])           │
T5.4 ─▶ T5.5                                   ▼
   ├──▶ T5.8 ───────────────▶ T5.9 ─▶ T5.10 ─▶ T5.11 ─▶ T5.13 [HW]
T5.6 ─▶ T5.7 (needs T5.1, T5.4) ─▶ T5.9    └─▶ T5.12
```

Tasks run one at a time in the order T5.1, T5.2, T5.3, T5.4, T5.5, T5.6, T5.7, T5.8, T5.9, T5.10, T5.11, T5.12. If the captures for T5.3 are late, T5.4 goes first; nothing else waits for them.

## 13. Change requests that this design needs

| CR | Subject | State |
|---|---|---|
| CR-26 | mapped weights above the free RAM: warning, not refusal | direction chosen by the operator 2026-12-30; text to approve |
| CR-27 | command `profile validate`, sequence keys, `--force-oracle` | direction chosen by the operator 2026-12-30; text to approve |
| CR-28 | `null` for values that are not measured in `/v1/status` | to approve |
| CR-29 | five corrections of the oracle text: helper RAM, context × slots, hash inputs, overhead default, settings that LazyLlama does not own | to approve |
| CR-30 | shared context and busy slots in status and F1 | to approve |
| CR-31 | P5 creates only the tables that it uses; replay file and provider variable | to approve |

## 14. Left to the builder

Names of Rust types and fields that are not in this document, message wording, the split of files to stay under 400 lines, the channel type of the database thread, the block size of the hash, the text generator for validation prompts, and the exact F1/F3 layout inside the given content.
