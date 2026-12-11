# Phase 4 — Runtime Manager, Config v2, Helpers: Implementation Design

> **Spec:** `saltnitor-vnext` r2.8 · **Phase:** P4 (T4.0–T4.19) · **Gate:** G4 → `v0.4.0`
> **Status:** approved by the operator (2026-12-11) · **Date:** 2026-12-11
> **Approach (operator, 2026-12-11):** grow the P3 `runtime/` module into a manager of named instances; config v2 is the only config type in the program. Profile IDs keep their case (option c, CR-14).

This document says *how* P4 meets its requirements. It adds no scope. Where it and `requirements.md` disagree, the spec wins.

---

## 1. Intent

P3 made the daemon own one runtime. P4 makes the runtime **replaceable and honest**:

- A runtime is data (`[runtimes.<id>]`), not code. Switching upstream ↔ Codacus needs no source change (REQ-RT-010).
- Saltnitor knows what a build can do only from probing that build (INV-02). An unsupported setting never reaches a process (INV-03).
- TOML profiles are the single source of truth. The router preset is generated into the state dir. The live `router.ini` is never written again (DEC-04, fixes BD-06).
- CPU-only helper instances (embedding, rerank) run next to the main runtime and survive every main swap (DEC-18).

## 2. Goals, non-goals, anti-goals

**Goals:** every AC first due in P4 (`spec_lint.py --list-phase P4`, 52 requirements), G4 rows 1–5 green, D1/D2 ready for the operator.

**Not in P4:** oracle v2 and helper RAM admission (P5), leases and queueing (P6 — P4 has only an in-flight counter), benchmarks (P7), the MoE tuner page (P8), remote listeners (P9).

**Anti-goals:** no capability inferred from a runtime's id, name or path (REQ-RT-003/AC2); no `qwen`/`codacus` literal outside `src/runtime/codacus.rs` and the registry data (INV-11); no git/build in channel dirs (INV-12); no performance numbers in `src/` (INV-04).

## 3. Architecture

```
                         ┌──────────────── config/ ─────────────────┐
 config.toml (v1) ──▶ loader ──▶ migrate::to_v2 (in memory, warn) ──┐│
 config.toml (v2) ──▶ loader ──▶ schema_v2 + validation ────────────┴┴──▶ ConfigV2  (only type used below)
                                                                               │
 model/params.rs  (Appendix D as one data table)  ◀───────────────────────────┤
                                                                               ▼
 runtime/manager ──────────────────────────────────────────────────────────────────────────
   main:    Instance{ backend, guard, port 8080, ResidentUnit(runtime, env_hash, profile) }
   helpers: Instance{ backend, guard, port N, role }  × n          (never touched by main ops)
      │            │
      │            └── Backend (trait) ── LlamaCpp (upstream)  ── Codacus (capability mapping only)
      │                       ├── capabilities ◀── capability.rs: --help / --version / binary env probe
      │                       │                     / API probe / overrides  (provenance per item)
      │                       ├── fingerprint.rs (SHA-256 of server + libs, git facts, null when unknown)
      │                       └── validate.rs (profile ⇄ capabilities, RT-008)
      ├── env.rs     hermetic env: allowlist + runtime.env + profile.process_env  → env_hash
      ├── preset.rs  profiles ──▶ <state>/presets/<runtime>-<env_hash8>.ini  (sorted, atomic, one .bak)
      └── P3 guard.rs + process.rs (Spawner) reused; mod.rs Runtime/Managed refactored (§6.2)

 proxy/   /v1/chat/completions ─▶ main (ensure_lock, in-flight counter)
          /v1/embeddings, /v1/rerank ─▶ helpers (no lock, no counter)          proxy/helpers.rs
          /v1/models ─▶ profiles with serve=true and available                  proxy/openai.rs
```

### 3.1 Module layout (new and changed paths)

| Path | Task | Content |
|---|---|---|
| `src/config/schema_v2.rs` | T4.1, T4.18 | serde types for v2, incl. `[runtimes]`, `[profiles]`, `[helpers]`, `[[security.keys]]` |
| `src/config/validation.rs` | T4.1 | exists (v1 diagnostics); extended with v2 semantic checks (REQ-CFG-006/AC1); availability is *not* here |
| `src/config/migrate.rs` | T4.6 | `v1 + router.ini → v2` (pure fn) + `config migrate` writer |
| `src/config/reload.rs` | T4.2 | SIGHUP / `config reload`: validate fully, then swap an `Arc<ConfigV2>` |
| `src/model/params.rs` | T4.3 | the registry table + `derive_baseline()` |
| `src/runtime/backend.rs` | T4.4 | `Backend` trait (REQ-RT-001) |
| `src/runtime/manager.rs` | T4.4 | named instances, resident unit, switch, apply |
| `src/runtime/llama_cpp.rs` | T4.4 | upstream backend |
| `src/runtime/env.rs` | T4.4 | hermetic env + hash |
| `src/runtime/preset.rs` | T4.5 | preset INI generation |
| `src/runtime/capability.rs` | T4.7 | probes, `CapabilitySet`, provenance |
| `src/runtime/fingerprint.rs` | T4.8 | fingerprint |
| `src/runtime/validate.rs` | T4.9 | profile validation, availability |
| `src/runtime/codacus.rs` | T4.13 | Codacus capability mapping (only place for the literal) |
| `src/runtime/channels.rs` | T4.14 | validate / promote / rollback records |
| `src/runtime/helpers.rs` | T4.18 | helper supervision |
| `src/proxy/helpers.rs` | T4.19 | the two helper routes |
| `src/storage/records.rs` | T4.14 | validation records (JSON, atomic) |

`src/runtime/mod.rs` keeps the P3 `Runtime` type only as long as T4.4 needs it; at the end of T4.4 the manager owns all spawning, and `mod.rs` re-exports. Every file stays ≤ 400 lines before tests.

## 4. Config v2 (T4.1, T4.2, T4.6, T4.18)

### 4.1 One type

The loader returns `ConfigV2` for both file versions. A v1 file (no `schema_version`) goes through `migrate::to_v2` in memory with a deprecation warning and writes nothing (REQ-CFG-005/AC1, REQ-MIG-007/AC7). Every module after the loader reads `ConfigV2` only; `ConfigV1` stays as the parse type for v1 files and the migration input. Today's `ConfigV1` consumers move in T4.1/T4.6:

| Consumer today | After P4 |
|---|---|
| `src/startup.rs`, `src/runtime/mod.rs` (`effective_mode`, `ManagedCfg`) | read `ConfigV2` |
| `src/cli/config_check.rs` | validates either version; for v1 also prints the in-memory v2 result and the deprecation note |
| `src/daemon/actions.rs` `/admin/tuner/apply` → `src/service/tuner_apply.rs` → `src/storage/router_ini.rs::upsert_file` (writes the live `router.ini`, BD-06) | removed in T4.15; replaced by the profile-params route (§11). `upsert_file` is deleted with it |
| TUI `app.router_ini` (`tui/state/mod.rs:110`) and the tuner gate (`tui/modes/tuner/keys.rs:205`) | replaced by "config is v2" (§11) | `schema_version` other than absent or `2` → `CONFIG_INVALID` (REQ-CFG-005/AC2).

### 4.2 Shape

```toml
schema_version = 2
[daemon]     # port, bind, shutdown_grace_ms, fallback_profile, timeouts.*
[security]   # require_auth = true (default in v2), control_key_env/file, [[security.keys]] {label, scope, env|file}
[storage]    # data_dir
[upstream]   # port = 8080 (loopback only)
[remote] [scheduler] [oracle] [telemetry]   # accepted and validated now (REQ-CFG-008/AC1); consumers arrive in P5, P6, P9
[runtimes.upstream]   type = "llama.cpp"; server = "…/llama-server"; env = {…}; capability_overrides = {…}; channel = "stable"
[profiles.a_std]      runtime = "upstream"; model = "…gguf"; ctx_size = …; ngl = …; extra_args = [...]; process_env = {…}; serve = true
[helpers.embed]       role = "embedding"; runtime = "upstream"; model = "…gguf"; port = 8091; threads = 4
```

Profiles also load from `profiles/<id>.toml` next to `config.toml` (REQ-CFG-009/AC1). ID pattern `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$` (CR-14); IDs equal ignoring case are duplicates, and a duplicate across inline and file names both locations (AC2). Helper IDs follow the same regex and must not equal a profile ID (REQ-CFG-014/AC2).

Secrets come only from `*_env` / `*_file`; a literal secret in v2 → `CONFIG_INVALID`; a key file readable by group/others or owned by another user → `CONFIG_INVALID` (REQ-SEC-003). v1 literals stay accepted with a warning (AC4).

### 4.3 Validation vs. availability

Two passes, kept apart on purpose:

```
parse ─▶ semantic validation (CFG-006/AC1)   ── fail ─▶ exit 2, CONFIG_INVALID file:line:col
             │  ports, enums, references, duplicates, non-loopback + no auth, helper port clashes
             ▼
       availability (CFG-006/AC2, PROF-010)   ── never fails startup
             runtime binary missing → RUNTIME_NOT_FOUND; model missing / not GGUF magic → MODEL_NOT_FOUND
             shown in /v1/status, CLI, TUI; such profiles leave /v1/models
```

### 4.4 Migration and profile IDs

`migrate::to_v2(v1, router_ini) -> Result<(ConfigV2, Vec<Rename>)>`:

- Each router section becomes a profile; keys map to registry params, others to `extra_args` (REQ-CFG-010/AC1).
- **ID case (CR-14):** IDs keep their case; uniqueness is case-insensitive.
- Any character outside the ID rule → `CONFIG_INVALID` naming the section. Two sections whose IDs differ only by case → `CONFIG_INVALID` naming both.
- `config migrate` backs up both files, writes atomically (REQ-CFG-012/AC1), and the written file validates.
- Property (REQ-CFG-010/AC2): `preset(to_v2(v1, ini))` is semantically equal to `ini` — same sections, same key/values.

The live `router.ini` is read only. After P4 nothing in `src/` writes it.

### 4.5 Live reload (T4.2, SHOULD)

SIGHUP or `config reload` → full load + validation → on success swap `Arc<ConfigV2>` and report settings that need a restart as `pending` (bind, ports, runtime binary of the running instance); on failure keep the old config and report the error (REQ-CFG-011). Removed `[[security.keys]]` stop authenticating at once (REQ-SEC-014/AC3). On each authenticated request the key's `label` is the client identity in the request log and status (AC2).

## 5. Parameter registry (T4.3)

One `static PARAMS: &[ParamSpec]` in `src/model/params.rs` encodes Appendix D: name, flag or env, type/range, scope, required capability, memory relevance, optimization off value and default state. Nothing else in the code maps a param to a flag (REQ-PROF-002). Flag *names* that vary by build (e.g. `--moe-cache-slots` vs `--moe-cache`) are resolved through the capability variant at use time (REQ-RT-004/AC2), not stored as a single string.

`derive_baseline(profile, caps)` sets every optimization to its off value, and writes the explicit off switch for default-on features (`--no-sched-async-cpu` when the capability variant says default-on). It is idempotent (REQ-PROF-006, property tests).

## 6. Runtime manager (T4.4, T4.5, T4.10, T4.11)

### 6.1 Backend trait (REQ-RT-001)

```rust
trait Backend: Send + Sync {
    fn id(&self) -> &str;
    fn executable(&self) -> &Path;
    fn fingerprint(&self) -> &Fingerprint;
    fn capabilities(&self) -> &CapabilitySet;
    fn validate_profile(&self, p: &Profile) -> Result<ResolvedArgs, CapabilityError>;
    fn start(&self, spec: &LaunchSpec) -> BoxFuture<'_, Result<RunningInstance, StartError>>;
    fn stop(&self, inst: &RunningInstance) -> BoxFuture<'_, Result<(), StopError>>;
    fn health(&self, inst: &RunningInstance) -> BoxFuture<'_, Health>;
}
```

`LlamaCpp` implements it for any llama.cpp build. `Codacus` wraps `LlamaCpp` and adds only capability mappings, env handling and bench/trace paths (REQ-RT-015). Which backend a runtime uses comes from its probed capabilities and `type`, never its id or path.

### 6.2 Instances and the resident unit

```
Manager
 ├─ main: Option<MainInstance>      resident unit = (runtime_id, env_hash, profile_id)   (REQ-RT-020)
 │        native_router? ─ yes ─▶ router mode: --models-preset <state>/presets/<rt>.ini
 │                       │                    --models-max 1, --no-models-autoload if capable (RT-022/AC1)
 │                       └ no ──▶ single-model mode: -m <model> --alias <profile-id> (RT-009/AC2)
 └─ helpers: BTreeMap<HelperId, HelperInstance>   (§8)
```

Start (REQ-RT-009/AC1): validate → resolve env → write preset (router) → spawn through the P3 guard with the hermetic env → own process group → logs captured → wait for `/health` within `timeouts.model_load_ms` → record PID and start time. `guard.rs` and `process.rs` (the Spawner thread, PDEATHSIG, 2 s orphan cleanup proven in G3) are reused unchanged. `runtime/mod.rs` is not: today `guard_command` inherits the daemon env and hard-codes `router_args(router_ini, port, key_file)`, and `Managed` is one instance bound to `proxy::UpstreamState`, the `ready` watch, `Shared` and the log ring. T4.4 turns it into a per-instance type: `Instance { launch: LaunchSpec (argv, env_clear + envs, port), ready: watch, logs: ring, pid }`. The main instance keeps feeding `UpstreamState`, `ready` and `Shared`, so the daemon, TUI and proxy work unchanged during T4.4. Health stays as P3: alive and `/health` OK within `timeouts.health_probe_ms` (REQ-RT-016).

**Presets and env groups (DEC-03).** Profiles of one runtime are grouped by `env_hash`. Each group gets its own preset `<state>/presets/<runtime>-<env_hash[..8]>.ini`, written atomically with one `.bak` (REQ-CFG-012/AC1). The router runs the group of the requested profile; a request for a profile in another group restarts the main instance as a new resident unit (REQ-PROF-011).

Router status is parsed from the fixture-verified `status.value` format and mapped to unit states (Appendix E); a model loaded that the daemon did not load → anomaly log, `DEGRADED`, unload (REQ-RT-022/AC2–AC3). This also fixes BD-32 (resident fast path).

Load/unload: `POST /models/load|unload` where `model_load_api` is probed; otherwise a 1-token warm request, and unload by restart in single-model mode (REQ-RT-017).

### 6.3 Hermetic env (REQ-RT-021)

`env::build(allowlist_from_daemon_env, runtime.env, profile.process_env) -> EffectiveEnv` starts from an empty env. `LLAMA_ARG_*`, `GGML_*`, `MOE_*` in the daemon's env are dropped with one warning each unless configured. `env_hash` = SHA-256 of the sorted `k=v` list; it is part of the resolved snapshot and the resident unit (REQ-PROF-009, REQ-PROF-011).

### 6.4 Switching and scope-aware apply (T4.10)

```
profile apply X ─▶ validate ─▶ (P4: oracle v1 decision, reported) ─▶ classify change
                                   same runtime & same env_hash & only MODEL params ─▶ reload model
                                   runtime or env_hash or PROCESS param changed     ─▶ restart main
                    take ensure_lock (new main requests wait behind it, as loads do today)
                    wait until in-flight counter == 0   ── admin --force ─▶ cancel active streams, go on
                    then restart / reload, release ensure_lock
```

The in-flight counter is an `AtomicUsize` guard held by each main-runtime proxy request for its whole stream. It is the interim drain rule until P6 leases (T4.10 Do). The switch **waits** for the drain (REQ-RT-010/AC1, T4.10 Done-when); there is no drain timeout in P4, so no new literal (INV-17). The CLI shows the active count while it waits and can be cancelled with Ctrl-C, which leaves the current runtime as it was. New main requests block on `ensure_lock` during the drain, the same rule that already holds during a load; this is not a queue (queues are P6). Helper requests never touch it. TUI and CLI state "restart" or "reload" before applying, and the TUI asks for confirmation with the active count (REQ-PROF-003/AC2, REQ-TUI-013).

`runtime use <id>`: same path with the profile's runtime replaced; revalidates every served profile against the new capabilities first.

### 6.5 External mode (T4.11)

External mode spawns nothing. Capabilities and fingerprint come from the configured binary path; lifecycle goes through `service/`. Runtime switching, env control and PID ownership report "unavailable: external mode". Helpers are not started in external mode (REQ-RT-019/AC1: spawn nothing); `status.helpers` shows each as `unavailable: external mode`, and the helper routes return 404 `ENDPOINT_NOT_SUPPORTED`.

## 7. Capabilities, fixtures, fingerprint (T4.7, T4.8, T4.13)

- Probes in order, each item keeping provenance and the evidence string: `--help` parse → `--version` → bench/trace executable presence → env-name scan of the server and its build-dir libs → post-start API (`/props`, `/models`, `/metrics`) → `capability_overrides` (provenance `override`) (REQ-RT-003/004).
- `--help` parsing is a pure function from text to `CapabilitySet`, so the exact set per fixture is asserted in tests (REQ-RT-005/AC2). Fixtures live in `tests/fixtures/runtimes/<runtime>/<commit>/`. The operator captures them `[HW]`; the agent never builds them.
- Helper role flags `--embedding`, `--rerank`, `--pooling` are capabilities too (`embedding`, `rerank`), probed from help like the rest.
- Fingerprint: runtime id, repository, branch, commit, SHA-256 of `llama-server` and the `libllama`/`libggml*` it loads from its build dir, build date, compiler, CUDA version, capability set. Each field has a source; unknown → `null` (REQ-RT-006, INV-18). REQ-RT-007: in P4 the records that exist — validation records (§10) and the P3 crash dump — store the fingerprint; benchmark and observed-memory records store it when they are created (P5, P7), through the same `Fingerprint` type. Git facts are read from files (`.git/HEAD`, refs) — no `git` subprocess in channel dirs (INV-12).
- Codacus: every flag/env name comes from its fixtures; a name absent from the fixtures means the capability is absent (REQ-MOE-011).

## 8. Helper instances (T4.18, T4.19)

```
daemon start ─▶ for each [helpers.<id>]:
                   available? (binary, model GGUF) ── no ─▶ status: unavailable (reason)
                   role capability present?        ── no ─▶ status: RUNTIME_CAPABILITY_MISSING, no spawn
                   spawn: guard ─▶ llama-server -m <model> --alias <id> --host 127.0.0.1 --port <port>
                                   <role flag(s) from capability set> --n-gpu-layers 0 [--threads n] [--ctx-size n]
                          env: hermetic + CUDA_VISIBLE_DEVICES="" + helper process_env
                   health ─▶ status.helpers[id] = {role, state, pid, port, health, restarts}
crash ─▶ restart with back-off (§6 recovery.backoff_initial_ms / backoff_max_ms), main untouched
```

- Each helper is a separate `HelperInstance` with its own guard, task and state. The manager's main-instance operations take a lock that helpers never take, so no main start/stop/switch/swap can reach a helper (REQ-RT-023/AC4).
- Daemon exit: the same guard/PDEATHSIG path as main, so the 2 s cleanup of REQ-SVC-002/AC1 holds per helper (AC5).
- Helper restart is owned by the daemon's background-task supervisor (`src/daemon/tasks.rs`), one supervised task per helper, with the §6 `recovery.backoff_*` values (2 000 / 60 000 ms). The crash-loop give-up (`crash_loop_max`, SVC-008) is not applied to helpers in P4; it arrives with SVC-008.
- Helper failure does not set the daemon to `DEGRADED`; it shows in `status.helpers` and the log (REQ-ERR-004/AC2).
- Routes (REQ-PRX-021): `POST /v1/embeddings` and `POST /v1/rerank` with inference auth. The body is read with `proxy/streaming.rs::read_body_limited` (same limit as chat) and only `model` is extracted with a small JSON read — `validate_chat_body` is chat-specific and not used. The original bytes are forwarded and the response is streamed back unchanged. Unknown or wrong-role `model` → 404 `MODEL_NOT_FOUND`; no helper of that role → 404 `ENDPOINT_NOT_SUPPORTED`; a known helper that is not `ready` → 503 `RUNTIME_UNHEALTHY`. No `ensure_lock`, no in-flight counter, no `wait_upstream`, no main readiness watch (REQ-PRX-021/AC3).
- `fake-llama-server` gains `--embedding`/`--rerank` in its help text and the two endpoints with scenario-driven bodies, so all helper tests run without a GPU.

## 9. Validation, availability, `/v1/models` (T4.9)

`validate_profile` checks every typed param and every `extra_args` flag against the capability set and the `--help` flag set. Any unsupported item → `RUNTIME_CAPABILITY_MISSING` listing them, **before** any spawn (REQ-RT-008/AC1–AC2). Params accepted but ignored in the mode (sampler keys in router presets) are rejected with the reason (AC3). `/v1/models` lists only `serve = true` profiles whose runtime and model are available; no upstream-internal IDs such as `default` (REQ-PRX-014). `serve = false` → 404 `MODEL_NOT_FOUND` (REQ-PROF-007).

## 10. Channels, validation records, promotion (T4.14)

`runtime validate <id>` runs capability validation and a protocol smoke test against a scratch start of that runtime on a free loopback port with a served profile, then stores a record `{runtime, binary_sha256, fingerprint, pass, evidence_ids, at}` under `storage.data_dir/validation/` (atomic). `runtime promote <candidate> --to <target>` refuses with `VALIDATION_REQUIRED` unless a passing record matches the candidate's *current* binary hash; on success it rewrites the target runtime's paths in the config atomically with `toml_edit` and records the previous build for rollback (REQ-RT-013). `examples/runtimes/build-codacus.sh` is an operator script; `src/` never runs it. `docs/runtimes.md` describes the channel layout `~/ai-runtimes/{upstream,codacus-stable,codacus-testing}` (REQ-RT-011, T4.14/T4.17), and `examples/profiles/*.toml` are data only (REQ-PROF-004, T4.17).

## 11. Tuner (T4.15)

F2 Runtime, F3 Models, F4 Tuner (Compute / Context-KV / Speculation / Server). Each control is one registry param; unsupported → hidden or disabled with the reason; each shows its scope label. Apply sends `POST /admin/profile/<id>/params` to the daemon, which edits the profile TOML with `toml_edit` (atomic, `.bak`, comments kept — REQ-CFG-012/AC2) and schedules reload/restart through §6.4. **With a v1 config the tuner is read-only** and says "run `saltnitor config migrate` first", because writing a v2 profile into a v1 file would silently change its schema (operator, 2026-12-11). This removes today's v1 tuner path that edits the live `router.ini` (BD-06); `docs/upgrade.md` says so, and a test asserts the read-only message. The MoE page is absent in P4 (P8, REQ-TUI-004/AC4). "Derive baseline" writes only the off values the active runtime's capabilities support, and lists any optimization it could not express.

## 12. Testing and the gate

- **T4.0 first** (independent author, operator approval): black-box G4 tests with two fake runtimes whose `--help` fixtures differ, plus the helper scenario. Nothing in §3–§11 is built before T4.0 is approved.
- Unit/property tests per task as the task's Done-when says; `[PROP]` ACs (CFG-010/AC2, CFG-012/AC2, RT-018/AC1, RT-020/AC1, PROF-006/AC1, AC3, TUI-004/AC1) use `proptest`.
- Every process test uses `fake-llama-server`; no test touches the GPU, the live router or the network. Fixture-capture and D1/D2 are `[HW]` operator steps.
- `scripts/check-invariants.sh` gains the fork/model-literal allowlist scan (REQ-CI-008/AC4, T4.16): `qwen`/`codacus` only in `src/runtime/codacus.rs` and the registry data.
- Coverage: the implementation plan carries a table mapping every `--list-phase P4` requirement to its task and this doc's section; `spec_lint.py --tests --phase P4` checks the tests.
- Gate claims to falsify: "runtimes switch without editing source", "unsupported settings never reach the runtime", "the tuner's controls really apply", "a chat model swap never stops a helper".

## 13. Build order

```
T4.0 ─▶ T4.1 ─▶ T4.3 ─▶ T4.4 ─▶ T4.5 ─▶ T4.6
                          │  └──▶ T4.7 [HW fixtures] ─▶ T4.8, T4.9, T4.11, T4.13 [HW build], T4.18 ─▶ T4.19
         T4.2 (after T4.1)                     T4.10 (T4.5, T4.8, T4.9) ─▶ T4.15
                                               T4.12 (T4.5, T4.6, T4.9) ─▶ T4.14 ─▶ T4.17;  T4.16 after T4.13
```

The operator's two `[HW]` captures (T4.7 upstream fixtures, T4.13 Codacus build + fixtures) are the only external waits; T4.1–T4.6 do not need them.

## 14. Operator decisions

1. **Profile-ID case: option c** (operator, 2026-12-11; CR-14). IDs keep their case and must be unique ignoring case; pattern `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`. The earlier "lowercase" answer was withdrawn because it conflicts with REQ-MIG-007/AC1, REQ-CFG-010/AC2 and T4.12.
2. **Tuner read-only on v1 configs (§11): yes** (operator, 2026-12-11).

## 15. Interface fixed for the G4 tests (T4.0 brief)

The T4.0 author tests against this surface; the builder must provide it exactly (`docs/superpowers/briefs/g4-runtime-brief.md`):

- `[daemon] default_runtime = "<id>"` selects the runtime started at daemon start; `runtime use` switches the live daemon and does not rewrite the config.
- Probes (`--help`, `--version`) run with the runtime's hermetic env, the same env the server gets.
- Presets live in `$XDG_STATE_HOME/saltnitor/presets/` (fallback `~/.local/state/saltnitor/presets/`).
- `runtime list --json` → `{"runtimes":[{"id","active","available","fingerprint":{"commit","binary_sha256"},"capabilities":{"<name>":{"present","provenance","evidence"}}}]}`; capability names are Appendix C plus `embedding`, `rerank`.
- `profile apply` / `runtime use` / `runtime promote` refusals exit 5 with `{"error":<code>,"message"}`; `config migrate --config FILE [--router-ini PATH]` rewrites FILE in place with a backup.
- `/v1/status` carries `helpers: {"<id>": {"role","state","pid","port"}}`.

## 16. Left to the builder

Exact serde field names inside the documented sections, error message wording, back-off numbers (from §6 defaults), the async strategy inside the `Backend` trait (REQ-RT-001 leaves it free), and the internal split of `manager.rs` to stay under 400 lines.
