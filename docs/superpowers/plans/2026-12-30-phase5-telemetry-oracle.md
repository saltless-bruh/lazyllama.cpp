# Phase 5 — Telemetry v2 and Oracle v2 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** the oracle decides from what is measured at that moment and from what was observed before, says how sure it is, and marks a profile stable only after a real workload.

**Architecture:** one `telemetry::Manager` measures (NVML, then `nvidia-smi`, or a replay file) and publishes a `watch<Arc<Snapshot>>`; `sample_now()` gives a fresh one. One `oracle::Oracle` joins snapshot, config hash, SQLite store and GGUF estimate, and calls one pure function `admission::judge`. All persistence is in `src/storage/`, behind one database thread.

**Tech Stack:** Rust 2024, tokio, axum 0.8, ratatui + insta, proptest, `fake-llama-server`. New crates: `nvml-wrapper` 0.13 (T5.1; MIT/Apache-2.0, loads the library at run time) and `rusqlite` 0.44 with `bundled` (T5.4; MIT, DEC-09). Each is justified in its commit message (REQ-ARCH-008) and checked by `cargo deny`.

**Spec:** `docs/superpowers/specs/2026-12-30-phase5-telemetry-oracle-design.md` (APPROVED 2026-12-30; "design" below) → `docs/specs/vnext/tasks.md` Phase 5 → `docs/specs/vnext/requirements.md` r2.16. The spec wins on conflict.

## Global Constraints

- **One task = one T5.x**, in the order below. Trailers `Task: T5.n`, `Refs: REQ-…`. Tick `tasks.md`, append `PROGRESS.md` and change the docs in the same commit (REQ-DOC-007/AC3).
- **SV after every task:** `cargo fmt --all --check`; `cargo clippy --all-targets --all-features --locked -- -D warnings`; `cargo test --all --locked`; `cargo test --test acceptance --locked -- --skip g5_`; `python3 docs/specs/vnext/tools/spec_lint.py`; `bash scripts/check-invariants.sh`. Also run `cargo test --test acceptance --locked g5_` and record which tests turned green.
- **Protected:** never edit `tests/acceptance/`, fixtures, approved snapshots, `scripts/gate.sh` or CI gate steps to pass. A defect there is a CR.
- **Structure:** ≤ 400 lines per file before `#[cfg(test)]`, ≤ 100 lines per fn. No file or directory under `src/` is named `manager`, `helper(s)`, `util(s)`, `common`, `shared`, `misc`.
- **Units:** all new memory values are `u64` MiB with the suffix `_mb`; headroom is `i64`. GB fields stay only in the old API fields (MIG-007).
- **§6 constants** are only in `src/config/schema.rs`, each with a `/// §6` line: `GPU_MS` 500, `CPU_MS` 1 000, `RAM_MS` 1 000, `PROC_MS` 2 000, `CONTEXT_WARN_PCT` 90, `RESERVE_VRAM_MB` 800, `RESERVE_RAM_MB` 1 024, `RISK_LOW_MB` 1 024, `RISK_MEDIUM_MB` 512, `OVERHEAD_VRAM_MB` 1 024, `VALIDATION_SEQUENCE` `["warmup","prompt:8192","prompt:32768","generate:256","cooldown:10"]`.
- **Honesty (INV-18):** a value that was not measured is `None`/`null` with a reason. Never `unwrap_or(0.0)`, never an old value shown as new.
- **INV-11:** no model-architecture or fork name in `src/` outside the present exceptions. The estimator recognizes shapes.
- **Tests:** no test reads the real GPU, the live router, the network, `~/ai-models`, `~/ai-runtimes`, `~/.config/lazyllama` or the daemon on :8765. The rigs set `LAZYLLAMA_GPU_PROVIDER`. Every AC test carries `/// Verifies: REQ-…/ACn`. A new TUI snapshot is `[HUMAN]`-approved: stop and show it.
- **Start-up:** the daemon accepts its first connection within `STARTUP_MS` (2 000). NVML, database open and hashing never run before the bind.
- **`[HW]` and `[HUMAN]` steps** belong to the operator: write the exact commands, stop, wait.

## Review Focus

1. **One GPU read fails at the moment of a swap** (driver busy): the next provider is asked before the load is refused as `telemetry_unavailable`. → Task 1 test `sample_now_asks_the_next_provider_when_one_read_fails`.
2. **More than one GPU in the host:** device 0 is used and the snapshot has a note; no value is a mix of two cards. → Task 1 test `second_gpu_is_noted_and_never_mixed_in`.
3. **The model file is replaced while its model is loaded:** the peak of the old file is not stored under the hash of the new one. → Task 7 test `peak_is_dropped_when_the_model_file_changed_since_the_load`.
4. **The database cannot be written** (disk full, read-only directory): requests and loads go on, one error is logged, status names the reason. → Task 4 test `write_failure_is_reported_once_and_never_blocks_a_load`.
5. **`profile validate` is ended with Ctrl-C during the 32K prompt:** no mark is set, the ensure lock is free, the next request is served. → Task 7 test `client_that_leaves_ends_the_sequence_without_a_mark`.

---

### Task 0: T5.0 — G5 acceptance tests (red) · independent author · `[HUMAN]` approval

**Files:**
- Create: `docs/superpowers/briefs/g5-oracle-brief.md`, `tests/acceptance/g5_{site,oracle,compositional}.rs`
- Modify: `tests/acceptance/{main.rs,harness.rs,README.md}`, `scripts/gate.sh` (G5 rows of `tasks.md`), `.github/workflows/ci.yml` (blocking step with `--skip g5_`, plus a `continue-on-error` step for `g5_`)

**Interfaces:** the brief fixes the black-box interface: replay format (design §5.3), `/v1/status` keys `oracle` and `runtime_load`, `ORACLE_REJECTED.details` (design §9.3), CLI `profile validate <id> [--force] [--force-oracle]`, exit codes 0/5/6, and the field names of Task 10 `Decision`. The author gets the brief, the spec and the harness, but not this plan's Tasks 1–12.

- [ ] **Step 1:** I write the brief. A separate Sonnet agent writes the tests. The harness sets `LAZYLLAMA_GPU_PROVIDER=nvidia-smi` for every G1–G4 daemon and CLI call, so the fake tool stays in use.
- [ ] **Step 2:** tests:
  - `g5_observed_config_is_exact_after_a_daemon_restart` (REQ-ORC-004/AC2)
  - `g5_two_gb_more_external_vram_turns_admission_into_a_refusal` (REQ-ORC-005/AC4)
  - `g5_confidence_and_risk_are_in_api_cli_and_tui` (REQ-ORC-006/AC1)
  - `g5_predicted_and_measured_peaks_are_stored_with_the_error` (REQ-ORC-009/AC1)
  - `g5_mapped_weights_above_free_ram_load_with_a_warning_and_no_mmap_is_refused` (REQ-ORC-005/AC2); sparse GGUF sized from the host's `MemTotal`
  - `g5_force_with_an_inference_key_is_403` (REQ-ORC-012/AC1)
  - `g5_load_is_not_stable_and_profile_validate_makes_it_stable` (REQ-ORC-014/AC1, AC2)
  - `g5_request_observe_restart_exact_then_external_load_rejects_the_larger_profile` (REQ-TST-014/AC1)
- [ ] **Step 3:** run `cargo test --test acceptance --locked g5_`. Expected: 8 fail, each for a missing feature, with the reason in the README's red-run table. `-- --skip g5_` passes.
- [ ] **Step 4: STOP `[HUMAN]`.** Show the tests, the `harness.rs` change, gate rows and CI step. After the approval commit with `Protected-change:`.

### Task 1: T5.1 — Telemetry providers with NVML

**Files:**
- Create: `src/telemetry/{nvml,replay,cadence}.rs`, `src/config/telemetry_cfg.rs`, `tests/telemetry_providers.rs`
- Modify: `src/telemetry/{mod,gpu,nvidia_smi,system}.rs`, `src/config/{schema_v2,validation_v2,schema,reload}.rs`, `src/daemon/{mod,server,wire}.rs`, `src/events.rs`, `src/tui/{bridge,events}.rs`, `src/tui/state/mod.rs`, `src/tui/modes/{dashboard,inspectors}/panel.rs`, `src/ui.rs` (test fixture), `src/runtime/lifecycle.rs` (`emergency_stop`), `src/startup.rs`, `tests/common/{daemon_proc,runtime_rig}.rs`, `Cargo.toml`, `docs/{configuration,operations}.md`
- Delete: `src/telemetry/hw_poller.rs`

**Interfaces:**
- Produces `config::TelemetryCfg { gpu_provider: GpuChoice::{Auto, Nvml, NvidiaSmi, Replay(PathBuf)}, gpu_ms, cpu_ms, ram_ms, proc_ms: u64, context_warn_pct: u8 }`. It replaces `ConfigV2.telemetry: toml::Table`. An interval of 0 is `CONFIG_INVALID`. `GpuChoice::from_env_or(cfg)` reads `LAZYLLAMA_GPU_PROVIDER` first. Add `telemetry` to `STARTUP_COPIES`.
- `telemetry::GpuReading { name: Option<String>, driver: Option<String>, total_mb: u64, used_mb: u64 /* with reserved */, note: Option<String>, processes: ProcessList, extended: GpuExtended }`; `ProcessList::{Listed(Vec<GpuProc>), Unavailable(String)}`; `GpuProc { pid: Pid::{Real(u32), RuntimeRoot}, name: String, used_mb: Option<u64>, reason: Option<String> }`; `GpuExtended { util_pct, mem_util_pct, temp_c, power_w, power_limit_w, clock_gr_mhz, clock_mem_mhz, fan_pct, pcie_rx_kb_s, pcie_tx_kb_s: Option<f64> }`.
- `trait GpuProvider: Send { fn name(&self) -> &'static str; fn read(&mut self, step: Step::{Periodic, Now}) -> BoxFuture<'_, Result<GpuReading, TelemetryError>>; }`; `trait SystemProvider: Send { fn cpu(&mut self) -> CpuReading; fn memory(&mut self) -> Result<MemReading { total_mb: u64, available_mb: u64 }, TelemetryError>; fn processes(&mut self) -> ProcessReading; }`; `trait RuntimeMetricsProvider: Send { fn read(&mut self) -> BoxFuture<'_, Result<RuntimeLoad, String>>; }` (`RuntimeLoad` is in Task 3; an empty struct until then).
- `Snapshot { at: Instant, gpu: Result<GpuReading, String>, gpu_provider: &'static str /* nvml | nvidia-smi | replay | unavailable */, memory: Result<MemReading, String>, cpu: Option<CpuReading> }`.
- `Manager::spawn(cfg: &TelemetryCfg, gpu: Vec<Box<dyn GpuProvider>> /* in fallback order */, system: Box<dyn SystemProvider>, tx: mpsc::Sender<Event>) -> Arc<Manager>`; `Manager::subscribe() -> watch::Receiver<Arc<Snapshot>>`; `async Manager::sample_now() -> Snapshot`.
- `Event::HardwareUpdate` and `Event::Tick` are sent each `cpu_ms`, from the last snapshot. Two fields change in `Event::HardwareUpdate` and `wire::HwSample`: `ram_used: Option<f64>` (`None` when `Snapshot.memory` is `Err`) and `cpu_load: Option<u64>` (`None` when `Snapshot.cpu` is `None`). The key stays on the wire with `null`. All other fields keep their shape. `App.ram_used` becomes `Option<f64>`, and `App` gets `cpu_load: Option<u64>`; a failed reading adds no point to `cpu_history`. The RAM and CPU titles show `n/a` for `None` (INV-18).

- [ ] **Step 1: Failing tests** (fake providers, paused clock):
  - `nvml_then_nvidia_smi_then_unavailable_with_reason` (REQ-TEL-002/AC1, AC2)
  - `daemon_runs_without_any_gpu_tool` (TEL-002/AC2): `PATH` without the tool, `LAZYLLAMA_GPU_PROVIDER=nvidia-smi` → `/v1/status.telemetry.vram_used_mb` is `null`
  - `no_subprocess_while_the_first_provider_works` (TEL-003/AC1): a fake first provider works and the fake `nvidia-smi` counts its starts → 0 after 10 periods
  - `each_value_has_its_own_cadence` (TEL-004/AC1): 500/1 000/1 000/2 000 ms → 8/4/4/2 reads in 4 s
  - `replay_serves_lines_in_order_and_keeps_the_last`, `replay_restarts_when_the_file_changes`, `sample_now_does_not_advance_a_replay`, `bad_replay_line_is_unavailable_never_the_old_value`, `env_variable_wins_over_the_key` (TEL-001/AC2)
  - `extended_values_are_null_when_not_supported` (TEL-009/AC1)
  - `failed_memory_read_is_null_on_the_wire_and_in_status`: a system provider with `memory() = Err` → `ram_used: null` in the telemetry event and `ram_used_gb: null` in `/v1/status`; the next good read restores the value
  - `unknown_ram_and_cpu_show_na_and_keep_no_old_value` (`src/tui/events.rs`, text assertion with `TestBackend`, no new snapshot): a good update, then one with `None` for both → the titles show `n/a`, and `cpu_history` has no new point
  - `reserved_memory_counts_as_used`: `memory.used` 9 766, `memory.reserved` 360 → 10 126; without the field → 9 766 and a note
  - `lost_driver_drops_the_handle_and_opens_it_again`, with one event for each direction
  - `sample_now_asks_the_next_provider_when_one_read_fails`, `second_gpu_is_noted_and_never_mixed_in` (Review Focus 1, 2)
- [ ] **Step 2:** `cargo test --test telemetry_providers` → FAIL (types missing).
- [ ] **Step 3:** implement. NVML runs on `spawn_blocking`; NVML device 0; `used` is the v1 value. `row_async_grep` of `gate.sh` stays clean: no `std::process::Command` in `src/telemetry`. Replace each `nvidia_smi::vram_*` caller outside the oracle with the manager.
- [ ] **Step 4:** the rigs set `LAZYLLAMA_GPU_PROVIDER=nvidia-smi` in `start_text`, for v1 and v2 configs. Tests pass; SV.
- [ ] **Step 5:** commit `T5.1: telemetry providers with NVML` (`Refs: REQ-TEL-001, -002, -003, -004, -009`).

### Task 2: T5.2 — Runtime attribution and per-PID GPU memory

**Files:** Create `src/telemetry/{attribution,resident_memory}.rs`, `tests/telemetry_attribution.rs`. Modify `src/telemetry/mod.rs`, `src/process/table.rs`, `src/runtime/instances.rs`, `src/runtime/external.rs`, `src/daemon/mod.rs`.

**Interfaces:**
- Produces `attribution::split(gpu: &GpuReading, tree: &Tree, helpers: &[(String, Vec<u32>)]) -> Attribution`, pure. `Tree { root: Option<ProcId { pid: u32, start_time: u64 }>, pids: Vec<u32> }`. `Attribution::{Known { runtime_mb: u64, external_mb: u64, helpers_on_gpu: Vec<(String, u64)> }, Unknown { reason: String }}`.
- `resident_memory::of(pids: &[u32]) -> Result<Rss { anon_mb: u64, file_mb: u64, shmem_mb: u64 }, String>`, from `/proc/<pid>/status`.
- `trait TreeSource: Send + Sync { fn main_tree(&self) -> Tree; fn helper_trees(&self) -> Vec<(String, Vec<u32>)>; }`, implemented for `Instances` (managed, `process::tree_of`) and `External` (PIDs of the unit's cgroup from `/sys/fs/cgroup`). `Manager::set_trees(Arc<dyn TreeSource>)`.
- `Snapshot` gains `attribution: Attribution`, `runtime_rss: Option<Rss>`, `runtime_root: Option<ProcId>`, `helper_rss: BTreeMap<String, Option<u64>>`.

- [ ] **Step 1: Failing tests:** `router_children_count_as_runtime`; `external_is_used_minus_runtime`: used 3 000, runtime 2 500 → external 500; `cgroup_pids_are_the_tree_in_external_mode`; `replay_runtime_pid_maps_to_the_root_and_is_external_without_one` (REQ-TEL-006/AC1). `missing_value_for_a_tree_pid_is_unknown_and_all_is_external` (AC2). `process_in_both_nvml_lists_counts_once`, `row_without_memory_is_null_with_a_reason` (REQ-PROC-007/AC1). `reused_pid_is_not_the_runtime` (start time differs). `helper_with_vram_is_external_and_logged_once` (REQ-ORC-016/AC2, first half).
- [ ] **Step 2–4:** fail → implement → pass; SV.
- [ ] **Step 5:** commit `T5.2: runtime attribution` (`Refs: REQ-TEL-006, REQ-PROC-007`).

### Task 3: T5.3 — Runtime metrics and shared context `[HW]` capture

**Files:** Create `src/telemetry/llama_metrics.rs`, `src/daemon/runtime_load.rs`, `tests/llama_metrics.rs`, `tests/fixtures/metrics/<build>/{metrics.txt,slots_idle.json,slots_busy.json,PROVENANCE.md}`. Modify `src/runtime/launch.rs` (`--metrics`), `src/daemon/server.rs`, `src/tui/modes/dashboard/panel.rs`, `tools/fake-llama-server/src/*` (`GET /slots`, `GET /metrics` from the scenario), `docs/cli.md`.

**Interfaces:**
- Produces `llama_metrics::parse_metrics(&str) -> BTreeMap<String, f64>`; `parse_slots(&str) -> Result<Vec<SlotUse { id: u32, n_ctx: u64, tokens: u64, busy: bool }>, String>`.
- `RuntimeLoad { slots_total, slots_busy: u32, context_total, context_used, context_cached_idle: u64, context_shared: bool }`; `RuntimeLoad::of(slots: &[SlotUse], profile_ctx: Option<u64>) -> RuntimeLoad`.
- `/v1/status.runtime_load`: this object, or absent when the runtime was not asked.

- [ ] **Step 1 `[HW]`: STOP.** Prepare a read-only script in `.superpowers/tools/phase5/` that captures the two endpoints of the running router, one time idle and one time during a request, with the key read from its file and never printed. The script removes prompts, request parameters and home paths. The operator runs it or tells me to run it. The live runtime has no `--metrics` yet; if `/metrics` refuses, capture it from a scratch start that the operator allows. **If the captures are late, do Task 4 first.** Commit the fixtures with `Protected-change:`.
- [ ] **Step 2: Failing tests:** `real_metrics_and_slots_fixtures_parse` (REQ-TEL-005/AC1). `two_busy_slots_of_a_shared_context_add_up`: 36 887 + 30 055 of 65 536 → used 66 942, shared, warning; `idle_cache_never_warns`; `warning_is_logged_once_per_crossing`; `idle_runtime_is_never_asked`; `request_has_autoload_false_and_loads_nothing` (fake record); `missed_answer_is_null_with_a_reason`; `prompt_text_in_the_answer_is_never_logged` (AC2). `busy_slot_without_a_request_shows_the_abandoned_line`. F1 snapshot `[HUMAN]`.
- [ ] **Step 3–4:** implement → pass; SV. `--metrics` is passed only with the capability `metrics`; the golden argv tests change with the reason in the commit.
- [ ] **Step 5:** commit `T5.3: runtime metrics and shared context` (`Refs: REQ-TEL-005, REQ-TUI-003, REQ-PRX-015`).

### Task 4: T5.4 — SQLite storage foundation

**Files:** Create `build.rs`, `src/storage/db.rs`, `src/storage/migrations/V0504__init.sql`, `tests/storage_db.rs`. Modify `src/storage/mod.rs`, `src/daemon/{mod,server}.rs`, `Cargo.toml`, `docs/operations.md`.

**Interfaces:**
- Produces `Db::open(dir: &Path) -> Result<Db, DbError>` (file `lazyllama.db`, mode 0600, WAL, foreign keys on); `async Db::call<T: Send + 'static>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> rusqlite::Result<T> + Send + 'static) -> Result<T, DbError>`; `DbError::{Unavailable(String), Newer { found: i64, known: i64 }, Query(String)}`. `Db` is `Clone`.
- `db::dir(cfg, env) -> PathBuf`: `storage.data_dir`, else `presets::state_dir(env)`, as `records::dir` does it.
- `build.rs` writes `$OUT_DIR/migrations.rs` with `pub static MIGRATIONS: &[(i64, &str, &str)]` (version, name, sql), sorted. A duplicate version or a bad file name stops the build.
- `V0504`: `runtime(id INTEGER PRIMARY KEY, fingerprint_json TEXT NOT NULL UNIQUE, first_seen TEXT NOT NULL)`; `model(hash TEXT PRIMARY KEY, path TEXT NOT NULL, size INTEGER NOT NULL, quant TEXT, arch TEXT, gguf_meta_json TEXT)`; `profile(resolved_hash TEXT PRIMARY KEY, profile_id TEXT NOT NULL, resolved_json TEXT NOT NULL)`.
- `/v1/status.storage: { "available": bool, "reason": string|null }`.

- [ ] **Step 1: Failing tests:** `empty_dir_migrates_to_the_newest_version`, `second_open_changes_nothing`, `journal_mode_is_wal`, `each_migration_is_one_transaction` (a failing test migration leaves `user_version` as it was) (REQ-BEN-002/AC1). `newer_database_is_not_touched` (bytes equal before and after), `damaged_file_is_not_deleted`, `daemon_starts_without_history_and_says_why`, `file_mode_is_0600`, `secret_env_values_are_withheld_in_stored_json`, `write_failure_is_reported_once_and_never_blocks_a_load` (Review Focus 4).
- [ ] **Step 2–4:** fail → implement → pass; SV; `cargo deny check`. The open runs after the bind.
- [ ] **Step 5:** commit `T5.4: SQLite storage foundation` (`Refs: REQ-BEN-002`).

### Task 5: T5.5 — Model hash cache

**Files:** Create `src/model/hash_cache.rs`, `src/storage/model_hashes.rs`, `src/storage/migrations/V0505__model_hashes.sql`, `tests/model_hash_cache.rs`. Modify `src/daemon/{mod,server}.rs`, `src/tui/modes/models/panel.rs`, `src/model/views.rs`.

**Interfaces:**
- `FileKey { path: PathBuf, size: u64, mtime_ns: i128, inode: u64 }`; `FileKey::of(&Path) -> io::Result<FileKey>`.
- `HashCache::spawn(db: Option<Db>, busy: impl Fn() -> bool + Send + 'static) -> Arc<HashCache>`; `want(&self, paths: Vec<PathBuf>)` (in priority order: resident, served profiles, helpers); `get(&self, path: &Path) -> HashState`; `HashState::{Ready { sha256: String, key: FileKey }, Pending { done_pct: Option<u8> }, Failed(String)}`; `subscribe() -> watch::Receiver<u64>` (a new number for each finished file).
- Table `model_hash_cache(path, size, mtime_ns, inode, sha256, at, PRIMARY KEY(path, size, mtime_ns, inode))`.

- [ ] **Step 1: Failing tests:** `second_start_hits_the_cache_and_reads_no_file`, `each_key_part_changes_the_answer` (size, mtime, inode), `progress_grows_while_hashing`, `file_changed_during_the_hash_is_hashed_again` (REQ-ORC-003/AC1). `requests_are_served_while_hashing`, `hashing_pauses_while_a_request_is_active`, `one_file_at_a_time` (AC2). `split_model_hash_covers_every_part`: the hash of a split model is the SHA-256 over the part hashes in order.
- [ ] **Step 2–4:** fail → implement (`rustix::fs::fadvise` `DontNeed` after each block) → pass; SV.
- [ ] **Step 5:** commit `T5.5: model hash cache` (`Refs: REQ-ORC-003`).

### Task 6: T5.6 — Configuration hash · test-first

**Files:** Create `src/model/config_hash.rs`, `tests/config_hash.rs`.

**Interfaces:**
- Produces `HashInputs { model_sha256: String, draft_sha256: Option<String>, server_sha256: String, libs: Vec<(String, String)>, capabilities: serde_json::Value, params: BTreeMap<String, serde_json::Value>, extra_args: Vec<String>, env: BTreeMap<String, String> }`, `Serialize`/`Deserialize`.
- `config_hash::inputs(p: &Profile, rt: &RuntimeDef, fp: &Fingerprint, model_sha256: &str, draft_sha256: Option<&str>) -> Result<HashInputs, String>`: params after the merge with `preset_globals`, only `mem_relevant` ones, each normalized by its `Kind` (`"8192"` and `8192` are equal; an off value equals unset).
- `HashInputs::digest(&self) -> String`: SHA-256 over canonical JSON (sorted keys). An env value goes in as its own SHA-256, so a stored `HashInputs` holds no secret.
- `config_hash::owned(cfg: &ConfigV2, external: bool) -> Result<(), String>`: `Err(reason)` with `legacy.router_ini` or external mode.

- [ ] **Step 1: Failing tests**, in `mod oracle { mod prop { … } }` of `tests/config_hash.rs`, so gate row 3 (`cargo test oracle::prop`) runs them: proptest `key_order_does_not_change_the_hash`; proptest `every_memory_relevant_param_changes_the_hash`, over all `PARAMS` rows with `mem_relevant` (REQ-ORC-002/AC2). Beside them: `inputs_are_model_runtime_params_extra_args_and_configured_env` (AC1); `threads_and_path_do_not_change_the_hash`; `extra_args_order_changes_the_hash`; `router_ini_and_external_mode_have_no_hash_and_a_reason`; `preset_global_equals_the_same_profile_param`.
- [ ] **Step 2–4:** fail → implement → pass; SV.
- [ ] **Step 5:** commit `T5.6: configuration hash` (`Refs: REQ-ORC-002`).

### Task 7: T5.7 — Peak windows, observed store, `profile validate`

Two commits: 7a (windows and store) and 7b (validation). One review for each.

**Files:**
- Create: `src/telemetry/windows.rs`, `src/storage/observed.rs`, `src/storage/migrations/V0507__observed_memory.sql`, `src/runtime/{profile_validation,validation_steps}.rs`, `src/daemon/runtime_admin/profile_validate.rs`, `tests/observed_memory.rs`, `tests/profile_validation.rs`
- Modify: `src/runtime/resolved.rs` (`model_sha256`), `src/proxy/{load_task,openai}.rs`, `src/daemon/reload.rs` (`fallback_warning`), `src/cli/{args,profile_cmd}.rs`, `src/config/schema_v2*.rs` (`tuner.validation_sequence`, `profiles.<id>.validation_sequence`), `tools/fake-llama-server` (usage tokens, OOM at a chosen request), `docs/{cli,configuration,operations}.md`

**Interfaces:**
- `windows::Window::open(rx: watch::Receiver<Arc<Snapshot>>, kind: WindowKind::{Load, ContextFill, Request, BenchmarkRun}) -> Window`; `Window::close(self) -> Peak { vram_mb: Option<u64>, ram_mb: Option<u64>, ram_fixed_mb: Option<u64>, samples: u32, dropped: Option<String> }`. `dropped` is the reason why the peak must not be stored: attribution unknown, or another runtime root.
- `observed::Identity { config_hash, inputs_json, runtime_fp_json, model_hash, resolved_hash, resolved_json, hardware_json: String }`.
- `observed::record(db: &Db, id: Identity, kind: WindowKind, peak: Peak)`, `find(db, config_hash) -> Option<Observed>`, `same_model_and_runtime(db, model_hash, server_sha256) -> Vec<Observed>`, `set_stable(db, config_hash, bool)`. `Observed { config_hash, inputs: HashInputs, startup_vram_mb, startup_ram_mb, context_vram_mb: Option<u64>, peak_vram_mb, peak_ram_mb, peak_ram_fixed_mb: u64, samples: u32, stable: bool, failures: Vec<i64>, first_seen, last_seen: String }`.
- `Step::{Warmup, Prompt(u32), Generate(u32), Cooldown(u32)}`, `Step::parse(&str) -> Result<Step, String>` (seconds for the cooldown). An empty list, or a list without a `generate` step, is `CONFIG_INVALID`.
- `POST /admin/profile/validate { profile, force, force_oracle, dry_run, stop_mark }` → `{ profile, stable: bool, steps: [{ step, ok, tokens, detail }], failure: string|null, config_hash }`; progress as `WireEvent::Log`.

- [ ] **Step 1 (7a): Failing tests:** `load_stores_startup_and_peak_with_stable_false`, `later_request_raises_the_peak_and_never_lowers_it`, `context_vram_is_null_before_a_validation`, `observation_survives_a_daemon_restart` (REQ-ORC-004/AC1, AC2). `peak_is_the_maximum_sample` (REQ-TEL-008/AC1). `model_hash_is_in_the_resolved_profile_and_changes_resolved_hash` (REQ-PROF-009/AC1). `record_has_the_whole_identity` (REQ-RT-007/AC1). `unknown_attribution_or_restarted_runtime_stores_nothing`; `no_observation_without_a_config_hash`; `peak_waits_for_a_pending_hash_and_is_then_stored`; `peak_is_dropped_when_the_model_file_changed_since_the_load` (Review Focus 3).
- [ ] **Step 2–4:** fail → implement → pass; SV; commit `T5.7: peak windows and observed store` (`Refs: REQ-TEL-008, REQ-ORC-004, REQ-PROF-009, REQ-RT-007`).
- [ ] **Step 5 (7b): Failing tests:** `load_alone_is_not_stable`, `completed_sequence_sets_stable` (REQ-ORC-014/AC1). `validation_runs_the_production_settings_and_the_profile_stays_resident`, `other_requests_wait_until_the_sequence_ends` (AC2). `oom_crash_error_and_operator_stop_set_no_mark`; `client_that_leaves_ends_the_sequence_without_a_mark` (Review Focus 5); `prompt_is_cut_to_the_context_and_recorded_with_its_real_size`; `step_with_less_than_95_percent_of_its_tokens_fails`; `external_mode_and_missing_database_refuse`; `cli_exit_codes_are_0_5_6` (REQ-CLI-001/AC1); `fallback_warning_names_profile_validate_and_ends_when_stable` (REQ-PROF-008/AC2).
- [ ] **Step 6:** implement. The prompt size comes from the ratio of words to `usage.prompt_tokens` that the warm-up reports; aim at 98 % of the target and correct one time if the result is below 95 %. `cache_prompt` is false. Reuse `stop_mark`, `to_the_end` and the `gone` pattern of `runtime validate`. Until Task 10, the present oracle is consulted.
- [ ] **Step 7:** tests pass; SV; commit `T5.7: profile validate` (`Refs: REQ-ORC-014, REQ-CLI-001`).

### Task 8: T5.8 — GGUF parser and estimator · test-first

**Files:** Create `src/model/{gguf,gguf_layout,estimate}.rs`, `tests/gguf_estimate.rs`, `tests/common/gguf_writer.rs`, `tests/fixtures/gguf/README.md` (the layouts in words). The invariant rule `artifact` rejects tracked `*.gguf` files, so `gguf_writer` writes each test file at test time: header and tensor table only, < 64 KiB.

**Interfaces:**
- `gguf::read(path: &Path) -> Result<GgufFile, GgufError>`; `GgufFile { arch: String, meta: BTreeMap<String, MetaValue>, tensors: Vec<TensorInfo { name: String, dims: Vec<u64>, bytes: u64 }>, parts: u32 }`. Limits: 1 000 000 tensors, 100 000 metadata keys, 16 MiB for one string; large arrays (vocabulary) are skipped, not kept.
- `estimate::estimate(f: &GgufFile, p: &Placement, overhead_mb: u64) -> Result<Estimate, NotEstimable(String)>`. `Placement { ngl: Option<i64>, n_cpu_moe: u32, override_tensor: Vec<(String, Buffer::{Cpu, Gpu})>, ctx: Option<u64>, ctx_is_per_slot: bool, parallel: u32, cache_type_k, cache_type_v: String, moe_cache: Option<(u64, MoeUnit::{Slots, Mib})>, ram: RamKind::{Mapped, Fixed}, cache_ram_mb: Option<u64> }`; `Placement::of(p: &Profile, rt: &RuntimeDef, caps: &CapabilitySet) -> Result<Placement, NotEstimable>`.
- `Estimate { vram_mb, ram_fixed_mb, ram_mapped_mb, weights_gpu_mb, kv_mb: u64, notes: Vec<String> }`.
- `estimate::overhead(db, arch: &str, server_sha256: &str) -> Option<u64>`: median of observed − weights − KV.

- [ ] **Step 1: Failing tests**, each expected value calculated by hand in the test text: `dense_model`, `moe_with_experts_on_the_cpu`, `mixed_attention_counts_kv_only_for_layers_with_k_and_v`, `tied_embedding_counts_the_output_on_the_gpu`, `override_tensor_first_match_wins`, `context_is_the_total_for_all_slots` (131 072 with 4 slots = 131 072 with 1 slot), `quantized_cache_types_use_their_row_size`, `no_mmap_mlock_and_host_register_make_ram_fixed` (REQ-ORC-007/AC1). `unknown_layout_missing_heads_sliding_window_or_missing_part_is_not_estimable` (AC2). Proptest `any_bytes_give_a_result_and_no_panic`; `huge_counts_allocate_nothing`; `overhead_is_the_default_before_the_first_observation` (1 024).
- [ ] **Step 2–4:** fail → implement → pass; SV; `fork-literal` scan clean, no architecture name in `src/`.
- [ ] **Step 5:** commit `T5.8: GGUF parser and estimator` (`Refs: REQ-ORC-007`).

### Task 9: T5.9 — Prediction hierarchy · test-first

**Files:** Create `src/model/oracle/{mod,predict,heuristic}.rs`, `tests/oracle_predict.rs`. Delete `src/model/oracle.rs` (its pure functions move unchanged to `heuristic.rs`).

**Interfaces:**
- `Tier::{ExactObserved, Interpolated, GgufEstimate, Heuristic, Unknown}`, serialized as in REQ-ORC-001/AC1.
- `Prediction { tier: Tier, vram_mb, ram_fixed_mb, ram_mapped_mb: Option<u64>, notes: Vec<String> }`.
- `predict::predict(i: &PredictInputs) -> Prediction`, pure. `PredictInputs { config: Result<HashInputs, String>, exact: Option<Observed>, peers: Vec<Observed>, estimate: Result<Estimate, NotEstimable>, meta: ProfileMeta, ram: RamKind }`.
- `heuristic::estimate_footprint` keeps its results. New: `heuristic::applies(&ProfileMeta) -> bool` (a parameter count was found, or both `est_*` values are set).

- [ ] **Step 1: Failing tests:** `tiers_apply_in_order` (one case for each tier, REQ-ORC-001/AC1). `interpolates_one_numeric_param_between_the_nearest_two`: 8 000 MiB at 32 768 and 9 000 at 65 536 → 8 500 at 49 152; `never_extrapolates`; `two_varied_params_do_not_interpolate`; `different_non_numeric_param_does_not_interpolate` (AC2). `pinned_heuristic_values_are_unchanged` (REQ-ORC-008/AC1). `name_without_a_size_and_without_est_is_unknown` (REQ-ORC-015/AC1, first half). `est_values_do_not_win_over_the_gguf_estimate`; `profile_without_ngl_gets_the_placement_note`.
- [ ] **Step 2–4:** fail → implement → pass; SV. `config check` prints a note for a profile with `est_*` that the file metadata replaces.
- [ ] **Step 5:** commit `T5.9: prediction hierarchy` (`Refs: REQ-ORC-001, REQ-ORC-008, REQ-ORC-015`).

### Task 10: T5.10 — Admission, risk, details, force · test-first

**Files:**
- Create: `src/model/oracle/{admission,service}.rs`, `tests/oracle_admission.rs`, `tests/oracle_force.rs`
- Modify: `src/proxy/{ensure,load_task,envelope,routes}.rs`, `src/runtime/switch.rs`, `src/daemon/runtime_admin.rs`, `src/daemon/runtime_admin/{channels,tuner_view,tuner_check,profile_validate}.rs`, `src/config/{schema_v2,validation_v2,migrate}.rs`, `src/cli/{args,profile_cmd}.rs`, `docs/{cli,configuration,upgrade}.md`, `CHANGELOG.md`

**Interfaces:**
- `admission::judge(p: &Prediction, m: &Measured, l: &Limits, known_failed: bool) -> Decision`, pure. `Measured { total_mb, used_mb, runtime_mb: Option<u64>, mem_available_mb: Option<u64>, runtime_ram_mb: u64 /* RssAnon + RssShmem */, helpers_pending_mb: u64, no_gpu_needed: bool, low: Vec<Low> }`; `Limits { reserve_vram_mb, reserve_ram_mb, risk_low_mb, risk_medium_mb: u64 }`; `Low::{AttributionUnknown, HelperUnmeasured, SettingsNotOwned}`.
- `Decision { ok: bool, reason: Option<Reason::{InsufficientVram, InsufficientRam, KnownFailed, UnknownPrediction, TelemetryUnavailable}>, confidence: Tier, confidence_low: Vec<Low>, risk: Risk::{Low, Medium, High, Reject}, required_mb, available_mb, headroom_mb /* each { vram, ram } */, fixed_ram_mb, mapped_ram_mb, config_hash: Option<String>, inputs: { total_mb, used_mb, runtime_mb, reserve_mb, … }, attribution: "known"|"unknown", warnings: Vec<String>, notes: Vec<String>, preview: bool, forced: bool }`, serialized in snake_case. It replaces `OracleVerdict` and `OomInfo`; the present GB fields are filled from it.
- `service::Oracle::new(manager: Arc<Manager>, db: Option<Db>, hashes: Arc<HashCache>, cfg)`; `async decide(&self, ask: Ask { profile: String, edited: Option<Profile>, preview: bool, force: bool }) -> Result<Decision, String>`. `ControlApi` and `Instances` hold the same `Arc<Oracle>`.

Where it is called, in this order:

```
preview decision ── refused ─▶ refuse now: no stream is cancelled, nothing is stopped
      │ ok
ensure lock ─▶ drain or --force ─▶ decide(fresh sample) ── refused ─▶ refuse, old model stays
      │ ok
restart / reload / load
```

The first check only protects active streams from a `--force` that leads to a refusal. The second one decides (REQ-ORC-010/AC1). In `switch.rs` it is at the end of `wait_turn`; in `ensure.rs` it is before `change_group`, and `change_group` does not ask again.

- [ ] **Step 1: Failing tests** (pure): `allocatable_vram_is_10988` (total 12 288, used 3 000, runtime 2 500, reserve 800; REQ-ORC-005/AC1, AC3). `two_gb_external_flips_a_10000_mb_prediction` (AC4). `fixed_ram_above_free_ram_is_refused`, `mapped_ram_above_free_ram_is_admitted_high_with_the_warning` (AC2). `risk_bands`: headroom 1 024 → LOW, 1 023 → MEDIUM, 512 → MEDIUM, 511 → HIGH, 0 → HIGH, −1 → REJECT; `low_confidence_does_not_change_the_risk` (REQ-ORC-006/AC1). `ready_helper_is_not_subtracted_twice`, `starting_helper_counts_the_rest_of_its_estimate`, `unmeasured_helper_counts_in_full_and_lowers_confidence` (REQ-ORC-016/AC1), `helper_vram_is_in_the_vram_term` (AC2). `unknown_tier_is_refused_unless_forced` (REQ-ORC-015/AC1). `missing_telemetry_refuses_with_its_reason`, `cpu_only_profile_without_a_gpu_skips_the_vram_line`. In `oracle::prop`: proptest `admission_is_monotonic` in external use, both reserves, fixed RAM and mapped RAM (REQ-ORC-005/AC5).
- [ ] **Step 2: Failing tests** (daemon with fake runtime and replay): `memory_taken_while_the_request_waited_is_seen_at_the_swap` (REQ-ORC-010/AC1); `rejection_has_every_field` (REQ-ORC-011/AC1); `force_with_an_inference_key_is_403_also_when_it_fits`, `forced_load_is_logged_with_its_outcome` (REQ-ORC-012/AC1, AC2); `force_on_apply_does_not_skip_the_oracle_and_force_oracle_does`; `refused_forced_apply_cancels_no_stream`; `tuner_preview_judges_the_edited_values`; `reserve_gb_and_mb_together_is_config_invalid`; `resident_profile_is_not_judged_again`.
- [ ] **Step 3–5:** fail → implement → pass; SV. `judge` gets a new signature, so `tests/config_examples.rs` calls the new one and keeps its assertions about the example profiles. A present test that asserts a decision against the total memory (BD-13) changes, with the reason in the commit message; no other expected value changes. Remove `nvidia_smi::vram_total_gb` and `vram_used_gb`.
- [ ] **Step 6:** commit `T5.10: admission, risk and force` (`Refs: REQ-ORC-005, -006, -010, -011, -012, -015, -016`). The changelog states the 403 as a changed behavior.

### Task 11: T5.11 — Predicted and actual, display

**Files:** Create `src/storage/decisions.rs`, `src/storage/migrations/V0511__oracle_decision.sql`, `src/tui/modes/models/forecast.rs`, `tests/oracle_display.rs`. Modify `src/proxy/ensure.rs` (`StatusOut`), `src/daemon/server.rs`, `src/model/views.rs`, `src/tui/modes/models/panel.rs`, `src/cli/{status,profile_cmd}.rs`, `docs/cli.md`.

**Interfaces:**
- `decisions::store(db, d: &Decision, profile: &str) -> i64`; `decisions::finish(db, id: i64, outcome: Outcome::{Ok, Oom, Failed}, peak: Option<&Peak>)`; `decisions::last_for(db, profile: &str) -> Option<Accuracy { tier: Tier, predicted_vram_mb, measured_vram_mb, predicted_ram_mb, measured_ram_mb: Option<u64>, vram_error_pct, ram_error_pct: Option<f64>, at: String }>`. Error = `(measured − predicted) / measured × 100`; `None` when measured is `None` or 0.
- `ModelRow.oracle: Option<Decision>`, `ModelRow.last_load: Option<Accuracy>`, `ModelRow.stable: Option<bool>`.
- `StatusOut { vram_used_gb, vram_total_gb, ram_free_gb: Option<f64> }`, keys always present.

- [ ] **Step 1: Failing tests:** `each_load_stores_prediction_measurement_and_error`, `failed_load_stores_its_outcome_and_null_measurement` (REQ-ORC-009/AC1). `models_screen_shows_predicted_available_headroom_confidence_and_risk` with the F3 snapshots fits, HIGH with the RAM warning, refused, low confidence (REQ-TUI-012/AC1, `[HUMAN]`). `status_has_the_last_decision_and_none_before_the_first` (REQ-PRX-015/AC2); `unmeasured_legacy_fields_are_null_with_their_keys` (AC1); `status_and_profile_show_print_the_same_decision`.
- [ ] **Step 2–4:** fail → implement → pass; SV. The present test of `src/proxy/tests.rs` that asks for `f64` gets its numbers from a replay (CR-28).
- [ ] **Step 5: STOP `[HUMAN]`** for the snapshots → commit `T5.11: predicted and actual` (`Refs: REQ-ORC-009, REQ-TUI-012, REQ-TUI-003, REQ-PRX-015`).

### Task 12: T5.12 — Known-failed configurations

**Files:** Create `src/storage/{failures.rs,migrations/V0512__oracle_failure.sql}`, `src/runtime/oom_watch.rs`, `tests/oracle_known_failed.rs`. Modify `src/model/oracle/service.rs`, `src/proxy/{load_task,openai}.rs`, `src/runtime/profile_validation.rs`.

**Interfaces:** `oom_watch::is_oom(line: &str) -> bool`, pinned by a table of real llama.cpp and CUDA allocation errors; `failures::mark(db, f: Failure { config_hash, kind: "GPU_OOM", at, memory_json, logs_tail })`, `failures::open_for(db, config_hash) -> Option<i64>`, `failures::clear(db, config_hash)`.

- [ ] **Step 1: Failing tests:** `oom_at_load_marks_the_hash_and_the_next_admission_is_known_failed`, `forced_load_is_still_possible`, `completed_validation_clears_the_mark`, `successful_load_alone_does_not_clear_it` (REQ-ORC-013/AC1). `oom_during_a_request_or_at_runtime_exit_marks_too`; `context_size_exceeded_is_not_an_oom`; `changed_param_is_a_new_hash_without_the_mark`; `mark_waits_for_a_pending_hash`; `no_mark_without_a_config_hash`; `log_tail_has_no_secret`; `message_names_profile_validate_force_oracle`.
- [ ] **Step 2–4:** fail → implement → pass; SV. All 8 `g5_` tests pass.
- [ ] **Step 5:** commit `T5.12: known-failed configurations` (`Refs: REQ-ORC-013`).

### Task 13: T5.13 — Oracle accuracy evaluation `[HW][HUMAN]`

- [ ] **Step 1:** write `.superpowers/tools/phase5/accuracy.sh` and its steps: `A_STD` or `A_FOCUS` (dense GPU placement), and `B` at two contexts. For each: predict (`GGUF_ESTIMATE`), `profile validate`, daemon restart, predict again (`EXACT_OBSERVED`). The script reads results from the CLI only.
- [ ] **Step 2: STOP.** The operator installs the build and runs the script, or tells me to run it.
- [ ] **Step 3:** write the errors per tier into `evidence/G5.md` against §6 (5/10/15 %). Record also: VRAM of `B`; whether RAM pinned by `host_register` is in Rss (design §12); whether `--metrics` reaches the router's children. A tier outside its target → a CR with the measured values, never a changed target.

### Task 14: Gate G5 preparation

- [ ] **Step 1:** `bash scripts/gate.sh G5`: rows 1–4 PASS. Write the rows into `docs/specs/vnext/evidence/G5.md`.
- [ ] **Step 2:** move the CI `g5_` step into the blocking acceptance step (`Protected-change:`, operator OK).
- [ ] **Step 3:** V: a verifier and a falsifier (Sonnet, neither one an implementer) on the two claims of the gate; fix rounds.
- [ ] **Step 4: STOP.** D1 (another CUDA process holds ≥ 2 GB) and D2 are operator steps. Never write the verdict.

---

## Coverage

| Design | Task | Design | Task |
|---|---|---|---|
| §5.1–5.3 providers, `used`, replay | 1 | §8.3 GGUF estimate | 8 |
| §5.4 attribution | 2 | §8.1, §8.4 tiers, settings not owned | 6, 9, 10 |
| §6 shared context | 3 | §9.1–9.3 formula, callers, force | 10 |
| §7.1 SQLite | 4 | §9.4 known failures | 12 |
| §7.2, §7.3 hashes | 5, 6 | §10 `profile validate` | 7 |
| §8.2 observed values | 7 | §11 display, `null` fields | 11 |

Differences from the `tasks.md` Files fields: `tests/fixtures/gguf/` holds only a README, because the invariant scan forbids tracked `*.gguf` files, and the tests write these files. The other new files are splits for the 400-line limit.
