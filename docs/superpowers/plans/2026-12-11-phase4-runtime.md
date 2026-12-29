# Phase 4 — Runtime Manager, Config v2, Helpers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** make the runtime data instead of code: config v2 with `[runtimes]`, `[profiles]` and `[helpers]`; capabilities probed from the real binary; unsupported settings refused before any spawn; runtime switching by CLI; a generated preset in the state dir; CPU-only embedding/rerank helpers that no main-runtime operation touches.

**Architecture:** the loader returns `ConfigV2` for both file versions (v1 converts in memory through `migrate::to_v2`). `src/runtime/` grows from one `Runtime` into `instances.rs`, which owns a main `Instance` and zero or more helper `Instance`s; each `Instance` is a `LaunchSpec` (argv, hermetic env, port) run through the unchanged P3 `guard.rs` + `process.rs`. Capabilities, fingerprint and validation are pure functions over captured text and files, tested against fixtures.

**Tech Stack:** Rust 2024, tokio, axum 0.8, reqwest 0.13, rustix, clap, serde/toml, ratatui + insta, proptest, `fake-llama-server`. New crates: `sha2` (fingerprint, T4.8; MIT/Apache-2.0) and `toml_edit` (comment-preserving writes, T4.14/T4.15; MIT/Apache-2.0) — each justified in its commit message (REQ-ARCH-008), checked by `cargo deny`.

**Spec:** `docs/superpowers/specs/2026-12-11-phase4-runtime-design.md` (APPROVED 2026-12-11) → `docs/specs/vnext/tasks.md` Phase 4 → `docs/specs/vnext/requirements.md` r2.10. Spec wins on conflict. The G4 tests on `vnext` (`tests/acceptance/g4_*.rs`, README "G4") fix the tested interface; never edit them.

## Global Constraints

- **Entry gate passed:** T4.0 (G4 tests, `0dfd4a5`) and T4.20 (rename) are done. Never edit `tests/acceptance/`, fixtures, snapshots or `scripts/gate.sh` to pass; a defect there is a CR.
- **One task = one T4.x**, in the order below (CLAUDE.md §2). Commit trailers `Task: T4.n`, `Refs: REQ-…`; tick `tasks.md` and append `PROGRESS.md` in the same commit.
- **SV after every task:** `cargo fmt --all --check`; `cargo clippy --all-targets --all-features --locked -- -D warnings`; `cargo test --all --locked`; `cargo test --test acceptance --locked -- --skip g4_`; `python3 docs/specs/vnext/tools/spec_lint.py`; `bash scripts/check-invariants.sh`. Also run `cargo test --test acceptance --locked g4_` and record which G4 tests turned green.
- **Structure:** ≤ 400 lines per file before `#[cfg(test)]`, ≤ 100 lines per fn; banned file names include `manager`, `helpers`, `helper`, `utils`, `common`, `shared`. So the design's `runtime/manager.rs` is **`runtime/instances.rs`**, `runtime/helpers.rs` is **`runtime/helper_instances.rs`**, `proxy/helpers.rs` is **`proxy/helper_routes.rs`** (tasks.md Files differ only by these names; recorded in PROGRESS).
- **No literals (INV-04/17):** §6 values only as consts in `src/config/schema.rs` with a `/// §6` line. New here: `RECOVERY_BACKOFF_INITIAL_MS: u64 = 2_000`, `RECOVERY_BACKOFF_MAX_MS: u64 = 60_000`. `qwen`/`codacus` literals only in `src/runtime/codacus.rs` and `src/model/params.rs` (INV-11).
- **Names (CR-14/15):** profile and helper IDs match `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, unique ignoring ASCII case, case kept everywhere. Product names are `lazyllama`/`LAZYLLAMA_`.
- **Paths:** presets `$XDG_STATE_HOME/lazyllama/presets/<runtime>-<env_hash[..8]>.ini` (fallback `~/.local/state/lazyllama/presets/`); validation records `<storage.data_dir>/validation/<runtime>-<unix_ms>.json`, `data_dir` default `$XDG_DATA_HOME/lazyllama` (fallback `~/.local/share/lazyllama`). All writes through `src/storage/` atomically (temp in same dir → fsync → rename, one `.bak`).
- **Processes:** exact PIDs/pgroups the daemon created (INV-09); runtime and helpers bind 127.0.0.1 only (INV-06/07); no `git`/`cmake`/`make` from `src/` (INV-12); no `unwrap`/`expect` on fallible paths outside tests.
- **Tests:** `fake-llama-server` only; never the live router, GPU, `~/ai-models`, `~/ai-runtimes`, `~/.config/lazyllama` or the operator's daemon on :8765. Every AC test carries `/// Verifies: REQ-…/ACn`. New TUI snapshots are `[HUMAN]`-approved: stop and show them.
- **`[HW]` steps** (T4.7 upstream capture, T4.13 Codacus build + capture) are the operator's: write the exact commands, stop, wait.

## Review Focus

1. **v1 config with an empty or missing `router_ini`** (external mode, no presets): the in-memory conversion yields zero router profiles and still starts; `/v1/models` lists the `[profiles.*]` that have a model file. → Task 6 test `v1_without_router_ini_converts_and_starts`.
2. **Two router sections differing only by case** (`B` and `b`): `CONFIG_INVALID` naming both, at load and at `config migrate` (nothing written). → Task 6 test `case_only_duplicate_sections_are_rejected`.
3. **Capability probe of a binary that hangs or exits non-zero on `--help`**: the runtime is unavailable with `RUNTIME_START_FAILED` and the probe's stderr; the daemon still starts within `STARTUP_MS`; no zombie. → Task 7 test `hanging_help_probe_times_out_and_marks_runtime_unavailable`.
4. **Helper port already in use** (another process holds it): that helper is `failed` with the port in the reason, the main runtime and the other helpers start. → Task 18 test `helper_port_in_use_fails_only_that_helper`.
5. **`runtime use` to the runtime already active**: exit 0, no restart, PID unchanged. → Task 10 test `use_of_the_active_runtime_is_a_no_op`.

---

### Task 1: T4.1 — Config schema v2

**Files:**
- Create: `src/config/schema_v2.rs`, `tests/config_v2.rs`, `examples/config/config.toml`
- Modify: `src/config/{mod,loader,validation}.rs`, `src/config/schema.rs` (§6 consts above)

**Interfaces:**
- Produces: `config::v2::ConfigV2 { daemon: DaemonCfg, security: SecurityCfg, storage: StorageCfg, upstream: UpstreamCfg, oracle: OracleCfg, runtimes: BTreeMap<String, RuntimeDef>, profiles: BTreeMap<String, Profile>, helpers: BTreeMap<String, HelperDef>, remote: toml::Table, scheduler: toml::Table, telemetry: toml::Table }` — all `#[serde(deny_unknown_fields)]`, `Serialize` for `config check`.
- `DaemonCfg { port: u16 = 8765, default_runtime: Option<String>, fallback_profile: Option<String>, preload_profile: Option<String>, runtime_process_mode: Option<ProcessMode>, service_name: Option<String>, max_body_bytes: u64, allow_query_token: bool, timeouts: Timeouts, process: ProcessCfg }`.
- `SecurityCfg { require_auth: bool = true, control_token_env/_file: Option<String>, client_key_env: Option<String>, keys: Vec<KeyDef { label, scope: KeyScope::{Inference, Admin}, env: Option<String>, file: Option<String> }> }`; `UpstreamCfg { port: u16 = 8080, api_key_env/_file: Option<String> }`; `OracleCfg { reserve_vram_gb, reserve_ram_gb: Option<f64> }`; `StorageCfg { data_dir: Option<PathBuf> }`.
- `RuntimeDef { kind: String /* serde "type", must be "llama.cpp" */, server: PathBuf, bench, moe_trace, root: Option<PathBuf>, branch, repository: Option<String>, env: BTreeMap<String,String>, capability_overrides: BTreeMap<String, bool>, channel: Channel::{Stable, Testing} = Stable }`.
- `Profile { runtime: String, model: PathBuf, params: BTreeMap<String, toml::Value> /* #[serde(flatten)], keys checked against the registry in Task 3 */, extra_args: Vec<String>, process_env: BTreeMap<String,String>, serve: bool = true, description: Option<String>, tags: Vec<String>, est_vram_gb, est_ram_gb: Option<f64> }`; `HelperDef { role: HelperRole::{Embedding, Rerank}, runtime: String, model: PathBuf, port: u16, threads: Option<u32>, ctx_size: Option<u32>, process_env: BTreeMap<String,String> }`.
- Produces: `config::Loaded { config: ConfigV2, version: SchemaVersion::{V1, V2}, path, source, notes }` (replaces `config: ConfigV1`); `config::validate_v2(&ConfigV2, file: &Path) -> Result<(), ConfigError>`; `config::availability(&ConfigV2) -> Availability { runtimes: BTreeMap<String, Result<(), Unavailable>>, profiles: …, helpers: … }` with `Unavailable { code: &'static str /* RUNTIME_NOT_FOUND | MODEL_NOT_FOUND */, reason: String }`.
- Until Task 6 lands, a v1 file loads through a temporary `v1_to_v2_minimal` (same fields, no router.ini read); Task 6 replaces it. Every caller of `Loaded.config` moves to `ConfigV2` here.

- [ ] **Step 1: Write failing tests** in `tests/config_v2.rs` (`/// Verifies:` per line):
  - `v2_example_parses_and_validates` — `examples/config/config.toml` → `Ok`, `version == V2`. (REQ-CFG-005/AC3, REQ-CFG-008/AC1)
  - `unsupported_schema_version_is_invalid` — `schema_version = 3` → `CONFIG_INVALID`. (REQ-CFG-005/AC2)
  - `v1_file_loads_with_deprecation_note` — no `schema_version` → `version == V1`, a note contains `deprecated`. (REQ-CFG-005/AC1)
  - `profile_ids_follow_pattern_and_case_insensitive_uniqueness` — `A_STD` ok; `a b` invalid; inline `[profiles.B]` + `profiles/b.toml` → error names both locations. (REQ-CFG-009/AC1, AC2)
  - `semantic_errors_fail` — profile with undefined runtime; port 0; unknown `type`; any key in `[scheduler]`/`[remote]`/`[telemetry]` (no keys defined before P5/P6/P9) → each `CONFIG_INVALID`; `require_auth = false` with only loopback listeners → valid. (REQ-CFG-006/AC1, REQ-SEC-002/AC2, REQ-RT-002/AC1)
  - `require_auth_defaults_true_in_v2` (REQ-SEC-002/AC1); `literal_secret_in_v2_is_invalid` — `control_token = "x"` under `[security]` → invalid (REQ-SEC-003/AC3); `labeled_keys_parse` (REQ-SEC-014/AC1).
  - `missing_binary_or_model_marks_unavailable_not_invalid` — `availability()` gives `RUNTIME_NOT_FOUND` / `MODEL_NOT_FOUND`; a file without `GGUF` magic → `MODEL_NOT_FOUND`. (REQ-CFG-006/AC2, REQ-PROF-010/AC1)
  - `helper_rules` — helper ID equal to a profile ID ignoring case; helper port equal to another helper's, to `upstream.port` or `daemon.port`; unknown role → invalid; missing model → unavailable. (REQ-CFG-014/AC1, AC2)
  - `fallback_profile_accepted` (REQ-PROF-008/AC1); `default_binds` — empty v2 → daemon 8765, upstream 8080. (REQ-REM-001/AC1); `profile_schema_fields` (REQ-PROF-001/AC1)
- [ ] **Step 2:** `cargo test --test config_v2` → FAIL (module missing).
- [ ] **Step 3:** Implement the types and `validate_v2` in `schema_v2.rs` + `validation.rs`; diagnostics keep the P1 `file:line:col` form via `serde_path_to_error`. Move every `ConfigV1` consumer (startup, daemon, runtime, cli `config check`, TUI) to `ConfigV2`.
- [ ] **Step 4:** Tests pass; `lazyllama config check --config examples/config/config.toml` exits 0; SV.
- [ ] **Step 5:** Commit `T4.1: config schema v2` (`Refs: REQ-CFG-005, -006, -008, -009, REQ-SEC-002, -003, -014, REQ-RT-002, REQ-PROF-001, -008, REQ-REM-001`).

### Task 2: T4.2 — Live reload

**Files:** Create `src/config/reload.rs`, `tests/config_reload.rs`. Modify `src/daemon/{mod,state,actions}.rs`, `src/cli/args.rs` (`config reload`).

**Interfaces:** Produces `config::reload::apply(current: &ConfigV2, next: Result<ConfigV2, ConfigError>) -> ReloadOutcome { Applied { pending_restart: Vec<String> }, Rejected { error: String } }`. The daemon holds the config as `tokio::sync::RwLock<Arc<ConfigV2>>`; SIGHUP and `POST /admin/config/reload` both call one fn `daemon::reload_config()`. Pending items: any change to `daemon.port`, `upstream.port`, the active runtime's `server`/`env`, a helper's `port`/`model`.

- [ ] **Step 1: Failing tests:** `invalid_reload_keeps_old_config_and_reports` (REQ-CFG-011/AC1, AC2); `valid_reload_lists_pending_restart_items` (AC3); `removed_key_is_rejected_after_reload` (REQ-SEC-014/AC3); `cli_reload_and_sighup_take_the_same_path` (daemon + fake; both produce the same `/v1/status.config` revision bump).
- [ ] **Step 2–4:** fail → implement → pass; SV. Key label on each authenticated request goes into the request log line as `client=<label>` (REQ-SEC-014/AC2, test `request_log_names_key_label`).
- [ ] **Step 5:** Commit `T4.2: live reload` (`Refs: REQ-CFG-011, REQ-SEC-014, REQ-CLI-001`).

### Task 3: T4.3 — Parameter registry

**Files:** Create `src/model/params.rs`, `tests/param_registry.rs`.

**Interfaces:** Produces `params::PARAMS: &[ParamSpec]` with `ParamSpec { name: &'static str, flag: FlagSpec::{Flag(&'static str), Variant(&'static str /* capability */), Env(&'static str)}, kind: Kind::{Int{min,max}, Float, Bool, Enum /* values from help */, Path, List}, scope: Scope::{Process, Model}, capability: Option<&'static str>, mem_relevant: bool, optimization: Option<Optimization { off: OffValue::{Unset, Value(&'static str), Flag(&'static str)}, default_on_capability_variant: Option<&'static str> }> }` — rows exactly Appendix D. `params::lookup(name) -> Option<&'static ParamSpec>`; `params::derive_baseline(p: &Profile, caps: &CapabilitySet) -> Profile`.

- [ ] **Step 1: Failing tests:** `every_appendix_d_param_is_one_row` (REQ-PROF-002/AC1); proptest `baseline_turns_every_optimization_off` (REQ-PROF-006/AC1); proptest `baseline_is_idempotent` (AC3); `default_on_variant_gets_explicit_off_switch` with a synthetic `CapabilitySet` whose `async_cpu_split` variant is default-on → `extra_args` contains `--no-sched-async-cpu` (AC2).
- [ ] **Step 2–4:** fail → implement → pass; SV. `CapabilitySet` here is the Task 7 type; create its struct now in `src/runtime/capability.rs` (types only, `present`, `variant`, `provenance`, `evidence`).
- [ ] **Step 5:** Commit `T4.3: parameter registry` (`Refs: REQ-PROF-002, REQ-PROF-006`).

### Task 4: T4.4 — Backend, instances, topology, hermetic env

**Files:** Create `src/runtime/{backend,instances,llama_cpp,env,launch}.rs`, `tests/runtime_instances.rs`. Modify `src/runtime/mod.rs` (becomes re-exports + `Mode`), `src/daemon/*` callers, `src/proxy/` (`UpstreamState` source).

**Interfaces:**
- Produces: `trait Backend: Send + Sync { fn id(&self) -> &str; fn executable(&self) -> &Path; fn fingerprint(&self) -> &Fingerprint; fn capabilities(&self) -> &CapabilitySet; fn validate_profile(&self, p: &Profile, mode: ServeMode) -> Result<ResolvedArgs, CapabilityError>; fn start<'a>(&'a self, spec: &'a LaunchSpec) -> BoxFuture<'a, Result<Running, StartError>>; fn stop<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Result<(), StopError>>; fn health<'a>(&'a self, r: &'a Running) -> BoxFuture<'a, Health>; }` (REQ-RT-001).
- `launch::LaunchSpec { argv: Vec<OsString>, env: EffectiveEnv, port: u16, log_tag: String }`; `env::build(daemon_env: &dyn Fn(&str)->Option<String>, runtime_env, process_env) -> (EffectiveEnv, Vec<String> /* warnings */)`; `EffectiveEnv::hash() -> [u8; 32]` over sorted `k=v`. Allowlist: `PATH HOME LANG LC_* TZ` plus `CUDA_*`/`LD_LIBRARY_PATH` only when set in `runtime.env`.
- `instances::Instances { main: Mutex<Option<MainInstance>>, helpers: HelperSet /* Task 18 */ }`; `ResidentUnit { runtime: String, env_hash: [u8;32], profile: String }`; `Instances::start_main(&self, unit: ResidentUnit) -> Result<Pid, StartError>`, `stop_main`, `restart_main`. The main instance keeps feeding `proxy::UpstreamState`, the `ready` watch, `Shared` and the log ring, as P3's `Managed` did.
- `ResolvedProfile { args: Vec<String>, env: EffectiveEnv, model_path, model_sha256: Option<String>, fingerprint: Fingerprint, resolved_hash: String }` (REQ-PROF-009).

- [ ] **Step 1: Failing tests** (fake runtime): `start_health_load_unload_stop` (REQ-RT-009/AC1, RT-016/AC1, RT-017); `unit_identity_change_restarts_with_new_pid` (RT-020/AC1 as a proptest over unit sequences: at most one main tree alive); `recorded_env_is_allowlist_plus_runtime_plus_profile` and `ambient_llama_arg_does_not_reach_runtime` with `LLAMA_ARG_CTX_SIZE=999` in the daemon env → not in the fake's env record, one warning logged (RT-021/AC1, AC2); `resolved_snapshot_has_env_and_hash` (RT-021/AC3, PROF-009/AC1).
- [ ] **Step 2–4:** fail → implement → pass; SV. `guard.rs`/`process.rs` unchanged; the guard `Command` gets `env_clear()` + `envs(spec.env)`. Investigate the CI flake in `tests/admin_transport.rs::previous_start_token_is_rejected` (new daemon saw the old lock after kill+wait) and fix its cause if it lies in daemon start/stop.
- [ ] **Step 5:** Commit `T4.4: backend trait, instances, hermetic env` (`Refs: REQ-RT-001, -009, -016, -017, -020, -021, REQ-PROF-009`).

### Task 5: T4.5 — Preset generation, router hardening, single-model mode

**Files:** Create `src/runtime/preset.rs`, `tests/runtime_preset.rs`, `tests/golden/presets/*.ini`. Modify `src/runtime/llama_cpp.rs`, `src/proxy/ensure.rs` (`router_loaded`).

**Interfaces:** Produces `preset::render(profiles: &[(&str, &ResolvedArgs)], globals: &[(String,String)]) -> String` (sorted sections and keys, `version` line and `[*]` only when the capability set's preset format has them); `preset::write(state_dir, runtime, env_hash, text) -> io::Result<PathBuf>` atomic + `.bak`; `router::ModelState::from_json(&Value) -> UnitState` mapping `status.value` per Appendix E (legacy `"status":"loaded"` string also accepted).

- [ ] **Step 1: Failing tests:** golden `three_profiles_render_exactly` (RT-018/AC2); proptest `render_is_order_independent_and_deterministic` (RT-018/AC1); `router_argv_has_models_max_1_and_no_autoload` (RT-022/AC1); `unloaded_model_is_never_autoloaded` (fake records no autoload); `status_value_maps_to_unit_state` for all six values (RT-022/AC2); `foreign_loaded_model_sets_degraded_and_is_unloaded` (RT-022/AC3); `single_model_argv_has_alias` (RT-009/AC2).
- [ ] **Step 2–4:** fail → implement → pass; SV. BD-32 closes here (the resident fast path reads `status.value`).
- [ ] **Step 5:** Commit `T4.5: preset generation and router hardening` (`Refs: REQ-RT-018, -022, -009`).

### Task 6: T4.6 — Config migration v1 → v2

**Files:** Create `src/config/migrate.rs`, `tests/config_migrate.rs`. Modify `src/cli/` (`config migrate`), `src/config/loader.rs` (replace `v1_to_v2_minimal`).

**Interfaces:** Produces `migrate::to_v2(v1: &ConfigV1, router_ini: Option<&str>, ini_dir: &Path) -> Result<(ConfigV2, Vec<String> /* notes */), ConfigError>`; `migrate::write(path, router_ini_path) -> Result<MigrateReport { backup: PathBuf, notes }, ConfigError>`. Mapping: `port`/`host` → `upstream.port` (host must be loopback); `control_port` → `daemon.port`; `llama_server` → `runtimes.default.server` (runtime id `default`); `runtime_process_mode`/`service_name`/`preload_profile`/`timeouts`/`process`/`max_body_bytes`/`allow_query_token` → `daemon.*`; `control_token_env/_file`, `client_key_env` → `security.*`; `reserve_*_gb` → `oracle.*`; `infer_bearer` literal → kept in memory with the REQ-SEC-003/AC4 warning, refused by `config migrate` with a hint to set `upstream.api_key_env`; `default_ngl`/`default_ctx`/`router_base` → dropped with a note; each router section → `[profiles.<section>]` (registry keys → params, others → `extra_args`), merged with a same-ID `[profiles.X]` v1 entry (`est_*`). `[*]` globals → runtime-level preset globals.

- [ ] **Step 1: Failing tests:** `known_good_ini_migrates_to_valid_v2` (CFG-010/AC1); proptest `preset_of_migrated_equals_original_ini` over generated INIs plus `known-good.ini` (AC2); `migrate_backs_up_and_writes_atomically`, `loading_v1_writes_nothing` (AC3, MIG-007/AC7); `v1_without_router_ini_converts_and_starts`; `case_only_duplicate_sections_are_rejected` (Review Focus 1–2).
- [ ] **Step 2–4:** fail → implement → pass; SV; `g4_migrate` should now pass its migrate steps.
- [ ] **Step 5:** Commit `T4.6: config migration v1 → v2` (`Refs: REQ-CFG-010, REQ-CFG-012, REQ-MIG-007/AC7`).

### Task 7: T4.7 — Capability discovery and upstream fixtures `[HW]` capture

**Files:** Modify `src/runtime/capability.rs`; Create `tests/runtime_capability.rs`, `tests/fixtures/runtimes/upstream/<commit>/{help.txt,version.txt,models.json}`.

**Interfaces:** Produces `capability::from_help(help: &str, version: &str) -> CapabilitySet` (pure); `capability::probe(server: &Path, env: &EffectiveEnv, bench: Option<&Path>, trace: Option<&Path>) -> Result<CapabilitySet, ProbeError>` (runs `--help`/`--version` with the hermetic env, timeout `STARTUP_MS`, kills its exact PID on timeout); `capability::probe_api(base: &Url) -> ApiCaps`; `CapabilitySet::apply_overrides(&BTreeMap<String,bool>)` (provenance `override`). Capability names = Appendix C + `embedding`, `rerank`.

- [ ] **Step 1 `[HW]`: STOP.** Ask the operator to run, on the reference host:
  `B=~/ai-models/llama.cpp/build/bin/llama-server; C=$(git -C ~/ai-models/llama.cpp rev-parse --short HEAD); D=tests/fixtures/runtimes/upstream/$C; mkdir -p $D; $B --help > $D/help.txt 2>&1; $B --version > $D/version.txt 2>&1` and one `/models` sample from a running router into `$D/models.json` (no tokens, no home paths). Commit with `Protected-change:` after review.
- [ ] **Step 2: Failing tests:** `upstream_fixture_parses_to_exact_set` (RT-003/AC1, RT-004/AC1, RT-005/AC2); `fake_a_and_fake_b_fixtures_differ_only_in_cpu_moe_and_override_tensor`; `id_and_path_never_change_the_set` (RT-003/AC2); `override_has_provenance_override`; `hanging_help_probe_times_out_and_marks_runtime_unavailable` (Review Focus 3).
- [ ] **Step 3–4:** implement → pass; SV; `g4_capabilities_*` pass.
- [ ] **Step 5:** Commit `T4.7: capability discovery and upstream fixtures` (`Refs: REQ-RT-003, -004, -005`).

### Task 8: T4.8 — Runtime fingerprint

**Files:** Create `src/runtime/fingerprint.rs`, `tests/runtime_fingerprint.rs`. Modify `Cargo.toml` (`sha2`), `src/daemon/actions.rs` (crash dump carries it).

**Interfaces:** Produces `Fingerprint { runtime_id, repository, branch, commit, server_sha256, libs: Vec<(String, String)>, build_date, compiler, cuda_version, capabilities: CapabilitySet }` where every field is `Sourced<T> { value: Option<T>, source: String }`; `fingerprint::compute(def: &RuntimeDef, caps: CapabilitySet) -> Fingerprint`. Git facts read from files (`<root>/.git/HEAD`, refs, `packed-refs`), never a `git` subprocess.

- [ ] **Steps:** failing `fixture_tree_yields_fields_with_sources` and `unknown_fields_are_null_with_reason` (RT-006/AC1, AC2), `crash_dump_carries_fingerprint` (RT-007/AC1) → implement → pass; SV → commit `T4.8` (`Refs: REQ-RT-006, -007`).

### Task 9: T4.9 — Profile validation and availability

**Files:** Create `src/runtime/validate.rs`, `tests/runtime_validate.rs`. Modify `src/proxy/openai.rs`, `/v1/status` (adds `unavailable: [{id, code, reason}]`).

**Interfaces:** Produces `validate::profile(p: &Profile, caps: &CapabilitySet, mode: ServeMode::{Router, Single}) -> Result<ResolvedArgs, CapabilityError { code: "RUNTIME_CAPABILITY_MISSING", params: Vec<String>, reasons: Vec<String> }>`; checks typed params via `params::lookup` and every `extra_args` flag against the help flag set; sampler keys in `Router` mode are rejected with "router presets ignore sampler settings".

- [ ] **Steps:** failing `unsupported_param_refused_before_spawn` (RT-008/AC1, AC2; fake records no argv), `sampler_param_rejected_in_router_mode` (AC3), `missing_model_absent_from_models_and_listed_unavailable` (PRX-014/AC2, PROF-010), `phantom_default_not_listed` (PRX-014/AC3), `serve_false_is_404_model_not_found` (PROF-007/AC1), `models_lists_served_available_profiles` (PRX-014/AC1) → implement → pass; SV → commit `T4.9` (`Refs: REQ-RT-008, REQ-PROF-010, REQ-PRX-014, REQ-PROF-007, REQ-CFG-006, REQ-PRX-015`).

### Task 10: T4.10 — Runtime switching and scope-aware apply

**Files:** Create `src/runtime/switch.rs`, `src/cli/runtime_cmd.rs`, `src/cli/profile_cmd.rs`, `tests/runtime_switch.rs`. Modify `src/proxy/` (in-flight guard), `src/daemon/actions.rs` (`POST /admin/runtime/use`, `/admin/profile/apply`, `/admin/profile/derive-baseline`), TUI confirmation in `src/tui/modes/*`.

**Interfaces:** Produces `proxy::InFlight` (`AtomicUsize` guard held for a whole main-runtime stream; helper routes never take it); `switch::plan(current: &ResidentUnit, next: &ResolvedProfile) -> Change::{None, ReloadModel, RestartProcess}`; `switch::execute(instances, change, force: bool) -> Result<SwitchReport, SwitchError>` — takes `ensure_lock`, waits for `InFlight == 0` (no timeout; `--force` cancels active streams), then reloads/restarts. CLI `runtime list|use [--force]`, `profile show|apply|derive-baseline <id> --as <new>`; JSON shapes per design §15; refusals exit 5 with `{"error","message"}`.

- [ ] **Steps:** failing `switch_waits_for_active_stream` (RT-010/AC1), `env_change_gives_new_pid` (PROF-011/AC1), `model_scope_change_keeps_pid` (PROF-003/AC1), `apply_states_reload_or_restart_first` (PROF-003/AC2, PROF-005/AC1), `runtime_list_json_has_commit_and_binary_hash`, `derive_baseline_writes_profile` (PROF-006/AC1), `use_of_the_active_runtime_is_a_no_op` (Review Focus 5), TUI `disruptive_action_shows_counts_and_confirms` snapshot (TUI-013/AC1, `[HUMAN]`) → implement → pass; SV; `g4_switch_*`, `g4_runtime_list_*`, `g4_unsupported_*` pass → commit `T4.10` (`Refs: REQ-RT-010, REQ-PROF-003, -005, -011, REQ-TUI-013, REQ-CLI-001, REQ-RT-006, REQ-PROF-006/AC1`).

### Task 11: T4.11 — External mode completion

**Files:** Modify `src/runtime/instances.rs`, `src/runtime/mod.rs`; Create `tests/runtime_external.rs`.

- [ ] **Steps:** failing `external_mode_spawns_nothing`, `switching_and_env_control_report_unavailable`, `external_mode_fingerprints_configured_binary`, `helpers_unavailable_in_external_mode` (RT-019/AC1, AC2; SVC-003) → implement → pass; SV → commit `T4.11` (`Refs: REQ-RT-019, REQ-SVC-003`).

### Task 12: T4.12 — Upstream backend parity

- [ ] **Steps:** run every P0–P3 test and the G1–G3 acceptance suites through `LlamaCpp` with no test edits (RT-014/AC1, MIG-003, MIG-007/AC1, AC2); fix production code only; record the run in PROGRESS → commit `T4.12` (`Refs: REQ-RT-014, REQ-MIG-007`).

### Task 13: T4.13 — Codacus backend and fixtures `[HW]`

**Files:** Create `src/runtime/codacus.rs`, `tests/runtime_codacus.rs`, `tests/fixtures/runtimes/codacus/<commit>/*`; `docs/specs/vnext/requirements.md` OQ-02 notes go through a CR, not a direct edit.

- [ ] **Step 1 `[HW]`: STOP.** The operator builds `thecodacus/llama.cpp` `perf` into `~/ai-runtimes/codacus-testing` and captures `--help`/`--version` of `llama-server`, `llama-bench`, `llama-moe-trace` into the fixture dir (same commands as Task 7, plus the two tools).
- [ ] **Steps:** failing `codacus_fixture_exact_set_and_variants` (RT-004/AC2: cache unit slots, async default-on), `absent_names_mean_absent_capability` (MOE-011/AC1), `baseline_passes_no_sched_async_cpu_if_fixture_confirms` (PROF-006/AC2), `codacus_adds_only_mappings` (RT-015/AC1, inspection note in PROGRESS) → implement → pass; SV → commit `T4.13` (`Refs: REQ-RT-015, REQ-RT-004, REQ-MOE-011, REQ-PROF-006`).

### Task 14: T4.14 — Channels, validation (smoke), promotion

**Files:** Create `src/runtime/channels.rs`, `src/storage/records.rs`, `tests/runtime_channels.rs`, `examples/runtimes/build-codacus.sh`. Modify `Cargo.toml` (`toml_edit`).

**Interfaces:** `channels::validate(def, instances) -> ValidationRecord { runtime, binary_sha256, fingerprint, pass, evidence_ids, at }` (capability validation + scratch start on a free loopback port + one chat); `records::save/latest_passing(runtime, sha)`; `channels::promote(candidate, target, config_path) -> Result<PromoteReport { previous: RuntimeDef }, PromoteError::ValidationRequired>` — atomic `toml_edit` rewrite of `[runtimes.<target>]` paths, previous build kept as `[runtimes.<target>.previous]`.

- [ ] **Steps:** failing `validate_stores_record_with_fingerprint` (RT-012/AC1, AC2), `promote_refused_without_record`, `promote_refused_after_hash_change`, `promote_is_atomic_with_rollback_pointer` (RT-013/AC1, AC2), `src_runs_no_build_tools` (`git grep` empty; RT-011/AC1) → implement → pass; SV; `g4_promotion_*` passes → commit `T4.14` (`Refs: REQ-RT-011, -012, -013, REQ-CLI-001`).

### Task 15: T4.15 — Tuner rework and new screens

**Files:** Create `src/tui/modes/{runtime,models,tuner}/` (per the P2 one-folder-per-mode layout; tasks.md's `screens/` path predates CR-11), `tests/tuner_props.rs`. Modify `src/daemon/actions.rs` (`POST /admin/profile/<id>/params`), `src/storage/` (toml_edit writer). Remove `/admin/tuner/apply`, `src/service/tuner_apply.rs`, `storage::router_ini::upsert_file`, `App.router_ini`.

- [ ] **Steps:** failing proptest `every_control_is_one_registry_param_and_applies` (TUI-004/AC1), `unsupported_control_hidden_or_disabled_with_reason` (AC2), `controls_show_scope_and_apply_writes_profile` (AC3), `pages_compute_ctx_spec_server` (AC4; MoE page absent until P8), proptest `toml_edit_round_trip_keeps_comments_and_order` (CFG-012/AC2), `v1_config_makes_tuner_read_only_with_message`; new F2/F3/F4 snapshots — **STOP for `[HUMAN]` approval** → implement → pass; SV → commit `T4.15` (`Refs: REQ-TUI-003, -004, -009, -013, REQ-CFG-012, REQ-PROF-006`).

### Task 16: T4.16 — Invariant scan: fork/model literals

- [ ] **Steps:** add `fork-literal` rule to `scripts/check-invariants.sh` (`(?i)qwen|codacus` in `src/` except `src/runtime/codacus.rs`, `src/model/params.rs`) plus a planted case in `scripts/test-check-invariants.sh` (CI-008/AC4) → both scripts pass; CI green → commit `T4.16` (`Refs: REQ-CI-008/AC4`).

### Task 17: T4.17 — Docs and examples (v0.4)

- [ ] **Steps:** write `docs/configuration.md` (every v2 key), `docs/runtimes.md` (channels layout `~/ai-runtimes/{upstream,codacus-stable,codacus-testing}`, capabilities, switching, helpers), extend `docs/upgrade.md` (v1 → v2, tuner read-only on v1, BD-06 removal), `examples/profiles/{qwen36-safe,qwen36-agent,qwen36-long}.toml` as data only; test `examples_validate` loads each; `git grep -in qwen36 src/` empty → commit `T4.17` (`Refs: REQ-DOC-002, -004, REQ-PROF-004`).

### Task 18: T4.18 — Helper instances and config

**Files:** Create `src/runtime/helper_instances.rs`, `tests/runtime_helpers.rs`. Modify `src/runtime/instances.rs`, `src/daemon/tasks.rs` (one supervised task per helper), `/v1/status` (`helpers: {id: {role, state, pid, port, health, restarts, reason}}`).

**Interfaces:** `HelperSet::start_all(&ConfigV2, &Caps)`; argv `-m <model> --alias <id> --host 127.0.0.1 --port <port> <role flags from caps: embedding → --embedding; rerank → --rerank --pooling rank> --n-gpu-layers 0 [--threads n] [--ctx-size n]`; env = hermetic + `CUDA_VISIBLE_DEVICES=""` + helper `process_env`. Restart back-off `RECOVERY_BACKOFF_INITIAL_MS`…`RECOVERY_BACKOFF_MAX_MS`, doubling. Helpers never take the main `Mutex` or `ensure_lock`.

- [ ] **Steps:** failing `helper_argv_and_env_have_no_gpu` (RT-023/AC1, AC2), `missing_role_flag_no_spawn_main_runs` (AC3), `helper_pid_survives_main_switch_and_main_crash` (AC4), `helper_crash_restarts_without_touching_main` (AC4, ERR-004/AC2), `no_helper_process_2s_after_daemon_sigkill` (AC5), `helper_port_in_use_fails_only_that_helper` (Review Focus 4) → implement → pass; SV; `g4_embedding_helper_*` passes its process steps → commit `T4.18` (`Refs: REQ-RT-023, REQ-CFG-014`).

### Task 19: T4.19 — Helper routes

**Files:** Create `src/proxy/helper_routes.rs`, `tests/proxy_helpers.rs`. Modify `src/proxy/routes.rs`.

**Interfaces:** `POST /v1/embeddings`, `POST /v1/rerank` (inference auth) → `read_body_limited` → read `model` only → helper of that role with that ID (exact match) → forward original bytes, stream response unchanged. Errors: unknown/wrong-role → 404 `MODEL_NOT_FOUND`; no helper of the role → 404 `ENDPOINT_NOT_SUPPORTED`; helper not ready → 503 `RUNTIME_UNHEALTHY`. No `ensure_lock`, `InFlight`, `wait_upstream`.

- [ ] **Steps:** failing `embeddings_and_rerank_are_byte_exact_with_auth` (PRX-021/AC1), `unknown_or_wrong_role_404`, `no_helper_of_role_endpoint_not_supported` (AC2), `helper_request_completes_during_main_load` (AC3) → implement → pass; SV; all 9 `g4_` tests pass → commit `T4.19` (`Refs: REQ-PRX-021`).

### Task 20: Gate G4 preparation

- [ ] **Step 1:** `bash scripts/gate.sh G4`; rows 1–5 PASS (row 1 = CI green on HEAD). Write `docs/specs/vnext/evidence/G4.md` with the rows.
- [ ] **Step 2:** Move the CI `g4_` step from `continue-on-error` into the blocking acceptance step (CR-9 pattern; `Protected-change:`, operator OK).
- [ ] **Step 3:** STOP. D1 (`runtime use upstream` ↔ `codacus-stable`) and D2 (tuner `ctx_size` in effect) are `[HW]` operator steps; V (independent verifier + falsifier on the four G4 claims) follows. Never write the verdict.
