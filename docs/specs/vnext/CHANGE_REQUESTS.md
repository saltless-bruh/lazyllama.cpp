# Change requests — saltnitor-vnext

CR-1 · 2026-09-28 · affects: T0.1, REQ-CI-001 (scope only) · found in: Phase 0 design
Problem: `.github/workflows/rust.yml` triggers only on `master`, so no P0 commit on `vnext` gets CI and the Definition of Done item "CI green on the pushed commit" cannot be met until T1.3. · Proposal: in T0.1, add `vnext` to the `push` and `pull_request` branch lists; change nothing else (T1.3 still owns the CI rework). · Impact: T0.1 Files gains `.github/workflows/rust.yml`.
Status: APPROVED (operator, 2026-09-28 — design D3)
Addendum 2026-09-29 (final review): the test step also needs `--workspace`, otherwise CI runs only the root crate and skips the fake runtime's 39 tests. Applied; APPROVED (operator, 2026-09-29).

CR-2 · 2026-09-28 · affects: T0.4, T0.3, T0.10, Appendix A evidence template · found in: Phase 0 design
Problem: controlled-environment tests alone cannot show that the upgraded system still works on the real machine. · Proposal: `fake-llama-server record` (R0: read-only GETs of `/health`, `/models`, `/v1/models`, `/props`, `/slots`, `/metrics`; sanitized; liveness + shape-drift table) and `replay_from` scenarios in T0.4; `scripts/real-check.sh` (R1, `[HW]`, operator "go" per run) in T0.10; captures under `tests/fixtures/captures/`; each gate's evidence reruns R0 + R1 and diffs against `captures/baseline/`. · Impact: T0.4, T0.10 scope; G0 needs the R1 baseline.
Status: APPROVED (operator, 2026-09-28 — design D6)

CR-3 · 2026-09-28 · affects: T0.10, REQ-TST-012/AC1 (means, not wording) · found in: Phase 0 design
Problem: required code-owner reviews on `vnext` block the agent's per-task pushes (design D4), and the operator is the only code owner. · Proposal: full protection (code-owner review) on `master`; `vnext` protected against force-push and deletion only. Protected-path changes on `vnext` go in commits with a `Protected-change:` trailer; `scripts/gate.sh` lists every protected-path change since the previous gate and the operator approves the list in `evidence/G<n>.md`; CODEOWNERS review applies to the `vnext → master` PR. · Impact: T0.10 text.
Status: APPROVED (operator, 2026-09-28 — design D7)

CR-4 · 2026-09-28 · affects: `docs/specs/vnext/tools/test_spec_lint.py` (spec tooling; no requirement) · found in: T0.1
Problem: `test_ticked_task_needs_progress_entry` seeded its defect by ticking the hard-coded task `T0.1` in a copy of the live `tasks.md`. Ticking T0.1 for real (T0.1 Done-when) removed the fixture text, so the self-test failed on every run after the first completed task. · Proposal (applied by the agent, pending approval): seed on the first still-unticked task and pre-write DONE lines for tasks already ticked; the `spec_lint` check under test is unchanged and still has to fail for the seeded task and pass once its DONE line exists. · Impact: none on requirements; the self-test keeps working through P11.
Status: APPROVED (operator, 2026-09-29)

CR-5 · 2026-09-28 · affects: BD register (REQ-MIG-006), REQ-ORC-001 · found in: T0.5
Problem: two footprint-heuristic errors not in BD-01…32: `parse_params_b` reads `0.5B` as 5 B (`src/control_api.rs:435`), and `parse_bpw` sends `Q4_0`/`Q4_1` to the 5.0 default (`src/control_api.rs:443`). Details in `baseline/DEFECTS.md` → Observations. · Proposal: add them to requirements.md §5 as BD-33 and BD-34, fixed by the oracle v2 work (REQ-ORC-001, GGUF metadata instead of names). · Impact: register grows to 34; no P0 test pins either behavior.
Status: APPROVED (operator, 2026-09-29) — applied in r2.3

CR-6 · 2026-09-29 · affects: REQ-MIG-002/AC1, REQ-MIG-002/AC3 · found in: G0 verification
Problem: AC1 requires the status and body of every control-API route to be pinned for success and error cases; AC3 forbids asserting a known defect as correct. Where the error status itself is the defect (BD-28 profile listing; BD-29 507-vs-503 and plain-text chat errors), no test can satisfy both. Six default-run tests currently pin such behavior, named `pins_bd28_*` / `pins_bd29_*`, each with a comment that the pin is not an endorsement. · Proposal: amend AC3 to "IF a behavior is a known defect (§5), THEN a characterization test that pins it SHALL be named `pins_bd<nn>_…`, SHALL state in a comment that it pins rather than endorses the behavior, and SHALL be updated by the task that fixes that defect; no other characterization test SHALL assert it." · Impact: no code change; the fixing tasks for BD-28/BD-29 must rewrite the named pins.
Status: APPROVED (operator, 2026-09-29) — applied in r2.4

CR-7 · 2026-10-09 · affects: T1.0 (Done-when), T1.8 (Files), T2.1 (Do), REQ-ARCH-002/AC1 · found in: Phase 1 design
Problem: T1.0 requires the acceptance tests to "compile … against the current code", but (a) `tests/` cannot import anything from a binary-only crate until T2.1 creates `src/lib.rs`, and (b) the process-control acceptance test calls an API that does not exist until T1.13. · Proposal: T1.8 creates `src/lib.rs` exposing P1's new modules plus `control_api`, `events`, `app`; `main.rs` imports from it; T2.1 becomes "extend `src/lib.rs`". The acceptance target is declared `[[test]] name = "acceptance", test = false` so a red suite does not break `cargo test`. T1.0's Done-when becomes: the tests compile, except tests that call a P1 API the author names in `tests/acceptance/README.md`, which may fail to compile only for that reason; failure output is recorded; the operator approves via CODEOWNERS review. · Impact: T1.0, T1.8, T2.1 text; REQ-ARCH-002/AC1 gains "(created in T1.8, extended in T2.1)".
Status: APPROVED (operator, 2026-10-08 — design P1-D3) — applied in r2.5

CR-8 · 2026-10-09 · affects: G1 row 6 (REQ-TST-007) · found in: Phase 1 design
Problem: G1 row 6 passes only with "no assertion or expected-value changes" under `tests/` and `**/snapshots/**`, but T1.8 must rewrite the CR-6 `pins_bd28_*`/`pins_bd29_*` pins, T1.13 adds `x`/`X` and PID/user columns to the inspectors and help, T1.15 changes the interrogator deck (PP/TG or `n/a`), and T1.16 changes the tuner title (BD-30). · Proposal: row 6 pass condition becomes "every changed assertion, expected value, or snapshot since the G0 commit sits in a commit that states why (REQ-TST-007/AC2) and carries a `Protected-change:` trailer, and the operator approves the list in `evidence/G1.md`". · Impact: G1 row text only; REQ-TST-007 unchanged.
Status: APPROVED (operator, 2026-10-08 — design §9) — applied in r2.5

CR-9 · 2026-10-09 · affects: tests/acceptance/g1_compositional.rs (REQ-TST-012; G1 rows 2 and 3), REQ-MIG-007/AC1 · found in: T1.11 (carried as a concern through T1.13), final whole-branch review
Problem: step 2 of `g1_compositional` asserts exactly one upstream `request` event after the authenticated chat and reads `upstream_requests[0]` for `x-request-id` (`tests/acceptance/g1_compositional.rs:81-90`). `ControlApi::ensure()` deliberately issues `GET /v1/models` before every chat to decide whether the model is already resident (the resident fast path preserved by REQ-MIG-007/AC1), so the fake records two requests and index 0 is the probe, not the chat. Evidence: gate rows 2 and 3 fail at `1601656`; the README's own byte-exactness note says the raw upstream answers `GET /v1/models` so `ensure` treats the model as resident. The test contradicts the behavior the spec requires and the harness its author wrote. The implementation keeps the probe. · Proposal (smallest amendment): in step 2 count only the chat requests, `let chat: Vec<_> = stack.fake.recorder.of_kind("request").into_iter().filter(|r| r["method"] == "POST" && r["path"] == "/v1/chat/completions").collect(); assert_eq!(chat.len(), 1, "step 2: chat requests {chat:?}"); assert_eq!(chat[0]["headers"]["x-request-id"], REQUEST_ID, "...");`, so the oracle tests the spec rather than the polling strategy. Same CR, two hardening items from the review: (a) step 4 can pass vacuously, so assert `of_kind("disconnect").is_empty()` before `drop(resp)`; (b) the harness `v1_config` should set a free `port` and a bogus `service_name` so the daemon never polls the live router at 127.0.0.1:8080 or tails `llama-router` (CLAUDE.md section 10). Note for the record: on a BD-32 router shape each chat also fires a 1-token warm-load POST, which inflates the request count and latency until the P6 scheduler. Alternative (a product design change, also for the operator): a short-lived residency cache fed by the 5 s `/v1/models` poller removes the extra round trip (REQ-PRX-007 direction); it is P6 territory and not proposed here. · Impact: `tests/acceptance/` only; no change under `src/`. After approval G1 rows 2 and 3 are expected to pass. Until it is decided, the `ci.yml` `acceptance` job stays `continue-on-error: true` (informational); flip it to blocking in the same change that makes the suite green, at G1 sign-off.
Status: APPROVED (operator, 2026-10-09 — delegated to the controller in session; applied as proposed)

CR-10 · 2026-10-09 · affects: scripts/gate.sh G1 row 6a (REQ-TST-007), CR-3, CR-8 · found in: final whole-branch review
Problem: row 6a flags every commit that touches anything under `tests/` (including new files) without a `Protected-change:` trailer. CR-3 protects only `tests/acceptance`, `tests/fixtures` and snapshots, and CR-8 asks for a trailer on "every changed assertion, expected value or snapshot since G0". Four commits (`f73eb19`, `ce14252`, `dac0b8d`, `558ae77`) add or modify the implementers' own tests under `tests/*.rs` and are false FAILs; one of them (`558ae77`) deletes a P1-authored host-dependent test, and REQ-PRX-008/AC2 is still covered by `a_connection_closed_before_headers_is_502_runtime_unhealthy`. The row is also too narrow in the other direction: `#[cfg(test)]` assertion changes in `src/` (the `pins_bd28_*`/`pins_bd29_*` rewrites in `src/control_api.rs`) are not inspected. · Proposal (smallest amendment, `scripts/gate.sh` is protected so the operator applies or approves it): `mapfile -t paths < <(git diff --name-only --diff-filter=MDR "$since" HEAD -- tests ':(glob)**/snapshots/**')` then `git log --format=%H "$since..HEAD" -- "${paths[@]}"` with the existing trailer loop (that is: the pathspec is `tests/acceptance`, `tests/fixtures` and `**/snapshots/**` plus MODIFIED, deleted or renamed, not added, files elsewhere under `tests/`), plus a heuristic `git log -G'assert' --format=%H "$since..HEAD" -- src` listed for operator judgement. Alternative with no script change: waive 6a in `evidence/G1.md`, listing the four commits as additive. History is not rewritten either way. · Impact: G1 row 6a text and script only; REQ-TST-007 unchanged.
Status: APPROVED (operator, 2026-10-09 — delegated to the controller in session; applied as proposed)

CR-11 · 2026-11-06 · affects: T2.7 Files (REQ-ARCH-003/AC1 — tree only) · found in: Phase 2 design
Problem: T2.7's Files field names `src/tui/{app,events,state}.rs`, `src/tui/screens/*` and `src/tui/widgets/*`, a layout split by layer: every screen's drawing in one place, every screen's key handling in another. The operator's stated pain is finding one feature's code in a long file (the hot-swap key handling); a layer split still scatters one screen across folders. REQ-ARCH-003/AC1 already says "The exact tree may differ". · Proposal: T2.7 Files becomes `src/tui/{mod,action,dispatch,state}.rs`, `src/tui/modes/<mode>/*` (one folder per mode — dashboard, hotswap, tuner, inspectors, console, help, search — each holding its keys, panel and mode-local state), `src/tui/widgets/*`. The Do field is unchanged: one input handler per mode, returning actions; renderers split. Design: `docs/superpowers/specs/2026-11-06-phase2-extraction-design.md` §4, §8. · Impact: T2.7 Files only. No requirement, AC, gate row or ID changes.
Status: APPROVED (operator, 2026-12-03 — approved with the Phase 2 design)

CR-12 · 2026-12-03 · affects: T2.5 Reqs/Files/Do/Done-when (REQ-ARCH-006/AC2) · found in: T2.0 (G2 red run, row 4a)
Problem: REQ-ARCH-006/AC2 forbids `sh -c` with formatted strings. The G2 row-4a grep finds two at `d52ce1c`: the port audit (`src/main.rs:595`, `ss -lptn 'sport = :{}'`), which T2.4's Do field covers, and the dependency preflight (`src/main.rs:104`, `command -v {}`), which no task names. Row 4a would stay red at G2. The Phase 2 implementation plan (`docs/superpowers/plans/2026-12-03-phase2-extraction.md`, Task 5) already moves the preflight to `src/service/preflight.rs` on a Rust `PATH` lookup with `find_in_path_*` tests; `tasks.md` does not say so. · Proposal: T2.5 cites REQ-ARCH-006/AC2; Files gains `preflight.rs`; a Do field says to replace the preflight's `sh -c` with a `PATH` lookup (same missing-dependency message); Done-when adds "no `sh -c` with a formatted command remains in `src/` (G2 row 4a)". Alternative considered: T2.4 (owner of the port-audit fix) — rejected to match the approved plan and keep the preflight in `service/`. · Impact: T2.5 fields only; REQ-ARCH-006 gains T2.5 in its generated Tasks list. No AC, gate row or ID changes.
Status: APPROVED (operator, 2026-12-03 — in session; T2.5 chosen over T2.4 to match the plan)

CR-13 · 2026-12-11 · affects: DEC-03, NG-11, REQ-PRX-020 (scope note), new DEC-18, REQ-RT-023, REQ-CFG-014, REQ-PRX-021, REQ-ORC-016, REQ-SCH-013; T4.0, new T4.18, T4.19; T5.10; T6.1; G4 row 2 and claims · found in: Phase 3/4 design (operator request, 2026-12-03; approach chosen 2026-12-11)
Problem: The operator wants a small **embedding** model and a small **reranker** model resident next to the main chat model, for personal RAG work, without either one evicting the chat model or taking VRAM: helpers run on CPU and system RAM only, the 12 GB GPU stays with the main model. The spec forbids it: DEC-03 allows one runtime process tree per host (`--models-max 1`), NG-11 excludes `/v1/embeddings`, and no `/v1/rerank` exists (REQ-PRX-020 returns 404). The installed llama-server needs a dedicated process per helper: `--embedding` ("use only with dedicated embedding models") and `--rerank` (`--pooling rank`). Phase 4 builds the runtime manager; designing it for exactly one tree now would force a rework later.
Proposal (approach A1, operator-chosen; rejected: A2 one CPU router holding both helpers — relies on per-model preset keys a router build may silently ignore (REQ-RT-005) and reintroduces the `--models-max` race; A3 helpers in the main GPU router — competes for VRAM and evicts the chat model):
- **DEC-03** amended: "One active **main** runtime process tree per host …"; add: "Helper instances (DEC-18) are separate process trees outside the router and outside the resident unit."
- **DEC-18** (new) — Helper instances: besides the main tree, the daemon runs zero or more helper instances, each its own llama-server process tree in single-model mode, CPU only, on loopback, loaded at daemon start and never swapped. Roles: `embedding`, `rerank`. Rationale: RAG helpers next to the chat model without VRAM use or eviction; one process per helper follows the upstream guidance for `--embedding`/`--rerank`.
- **NG-11** narrowed: "`/v1/responses` and `/v1/completions` in this spec cycle; `/v1/embeddings` only through helper instances (DEC-18, REQ-PRX-021)".
- **REQ-RT-023 — Helper instances** (MUST · P4 · T4.18 · DEC-18):
  - AC1 WHEN the daemon starts with helpers configured, the runtime manager SHALL start each helper as its own process tree (guard, own process group, hermetic env per REQ-RT-021, `127.0.0.1:<helper port>`), in single-model mode with `--alias <helper-id>` and the role's flag from the runtime's capability set, and SHALL report each in `/v1/status.helpers` with state and health. (T)
  - AC2 A helper SHALL use no GPU: its argv SHALL offload no layers (`--n-gpu-layers 0`, or the capability set's device-none option) and its env SHALL hide every GPU (`CUDA_VISIBLE_DEVICES=""`), both recorded in its env record. (T)
  - AC3 IF a helper's role flag is absent from the runtime's capability set, THEN the daemon SHALL NOT spawn that helper, SHALL report `RUNTIME_CAPABILITY_MISSING` for it, and SHALL keep the main runtime running. (T)
  - AC4 A main-runtime start, stop, switch, crash or model swap SHALL NOT stop or restart a helper (same PID), and a helper crash SHALL NOT affect the main runtime; a crashed helper SHALL be restarted with back-off and reported (REQ-ERR-004/AC2). (T)
  - AC5 WHEN the daemon exits, gracefully or by SIGKILL, every helper tree SHALL terminate within 2 s, as REQ-SVC-002/AC1. (T)
- **REQ-CFG-014 — Helper configuration** (MUST · P4 · T4.18): AC1 `[helpers.<id>]` SHALL take `role` (`embedding` | `rerank`), `runtime`, `model` (path), `port`, and optional `threads`, `ctx_size`, `process_env`. (T) · AC2 Validation SHALL reject a helper ID that equals any profile ID, a port equal to another helper's, the main upstream port or the control port, an unknown role, and a non-loopback bind; a missing model file SHALL mark the helper unavailable (REQ-CFG-006/AC2), not fail the daemon. (T)
- **REQ-PRX-021 — Helper routes** (MUST · P4 · T4.19 · DEC-18): AC1 The daemon SHALL serve `POST /v1/embeddings` and `POST /v1/rerank` with inference auth, select the helper whose ID equals the body's `model` and whose role matches the route, and forward request and response byte-exact (INV-01). (T) · AC2 IF `model` names no helper of that route's role, THEN the proxy SHALL return 404 `MODEL_NOT_FOUND`; IF no helper of that role is configured, THEN 404 `ENDPOINT_NOT_SUPPORTED` (REQ-PRX-020). (T) · AC3 A helper request SHALL NOT wait on, take, or block a main-runtime load or swap. (T)
- **REQ-ORC-016 — Helpers in RAM admission** (MUST · P5 · T5.10): AC1 The oracle's RAM term SHALL subtract every running helper's measured resident memory (RSS), or its estimate with `confidence = low` when unmeasured (INV-18). (T) · AC2 IF a helper is measured using VRAM, THEN the daemon SHALL log an anomaly and count it in the VRAM term. (T)
- **REQ-SCH-013 — Helpers are never evicted** (MUST · P6 · T6.1): AC1 The scheduler SHALL NOT unload, restart or swap a helper to admit a main-runtime load. (T) · AC2 Helper requests SHALL NOT take main-runtime leases or queue behind them. (T)
- **Tasks:** new **T4.18 — Helper instances and config** (Reqs REQ-RT-023, REQ-CFG-014; Depends T4.4, T4.7; Files `src/runtime/helpers.rs`, `src/config/schema_v2.rs`, `tests/runtime_helpers.rs`; fake-llama-server gains `--embedding`/`--rerank` and the two endpoints). New **T4.19 — Helper routes** (Reqs REQ-PRX-021; Depends T4.18; Files `src/proxy/helpers.rs`, `tests/proxy_helpers.rs`). T4.0 adds a black-box helper scenario: an embedding helper on the fake runtime keeps its PID through a main A→B→A switch, and `/v1/embeddings` is byte-exact. T5.10 cites REQ-ORC-016; T6.1 cites REQ-SCH-013. G4 row 2 adds REQ-RT-023 and REQ-PRX-021; G4 claims add "a chat model swap never stops a helper".
Impact: two decisions changed (DEC-03 scope, NG-11 narrowed), one new decision, five new requirements (IDs RT-023, CFG-014, PRX-021, ORC-016, SCH-013; no reuse), two new P4 tasks, citations added to T5.10/T6.1, G4 row 2 and claims. No existing AC changes meaning; REQ-PRX-020 still returns 404 for every other unimplemented path. Appendix I records the revision (r2.8). The operator, not the agent, picks the helper models and builds nothing new: the installed llama-server already has `--embedding`/`--rerank` (confirmed by T4.7's fixture capture).
Status: APPROVED (operator, 2026-12-11 — in session; applied as r2.8)

CR-14 · 2026-12-11 · affects: REQ-CFG-009/AC2, REQ-CFG-014/AC2 · found in: Phase 4 design review (`docs/superpowers/specs/2026-12-11-phase4-runtime-design.md` §14)
Problem: REQ-CFG-009/AC2 allows only lowercase profile IDs (`^[a-z0-9][a-z0-9._-]{0,63}$`). Router section names in use today are uppercase (`A_STD`, `A_FOCUS`, `B` in the operator's config; `[A_STD]` in `tests/fixtures/router/known-good.ini`). Lowercasing them on migration conflicts with three other parts of the contract: REQ-MIG-007/AC1 (the proxy SHALL CONTINUE TO accept the section name as `model`), REQ-CFG-010/AC2 (the migrated preset has the same sections), and T4.12 (every P0–P3 test passes with no edits). The proxy cannot map `A_STD` → `a_std` without rewriting the request body, which the byte-exact proxy forbids.
Proposal (operator chose option c, 2026-12-11; rejected: a — lowercase everywhere, which amends MIG-007/AC1, CFG-010/AC2 and T4.12 and renames every client's model names):
- **REQ-CFG-009/AC2** becomes: "IF a profile ID does not match `^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`, or two profile IDs are equal ignoring ASCII case, THEN the config loader SHALL fail with `CONFIG_INVALID`, naming both locations." IDs keep their case everywhere (config, preset section, `model`, `/v1/models`); lookup of a request's `model` stays exact.
- **REQ-CFG-014/AC2**: "a helper ID that equals any profile ID" becomes "a helper ID that equals any profile ID or other helper ID ignoring ASCII case"; helper IDs use the same pattern.
Impact: two ACs reworded; no IDs added, retired or reused. REQ-MIG-007, REQ-CFG-010 and T4.12 hold as written; existing configs, tests and clients need no change. `config migrate` keeps section names as they are and fails with `CONFIG_INVALID` on a case-only collision. Appendix I records r2.9.
Status: APPROVED (operator, 2026-12-11 — in session; applied as r2.9)

CR-15 · 2026-12-11 · affects: project name throughout the spec (DEC-15 binary name; every AC that names a `saltnitor` path, env var, unit, socket or file), new REQ-MIG-008; tasks.md references; CLAUDE.md · found in: operator request (2026-12-11), before T4.0
Problem: The operator renames the project from Saltnitor to **LazyLlama** (GitHub repo `lazyllama.cpp`). The spec names the binary (`saltnitor`, DEC-15), the config path (`~/.config/saltnitor/config.toml`), runtime files (`$XDG_RUNTIME_DIR/saltnitor/…`), state and history paths, env vars (`SALTNITOR_*`), systemd units (`saltnitor.service`, `saltnitor-system.service`) and the spec ID `saltnitor-vnext`. Cargo forbids `.` in package and binary names, so `lazyllama.cpp` cannot be the command. The operator's live install uses the old paths.
Proposal (operator choices, 2026-12-11: repo `lazyllama.cpp` + binary `lazyllama`; fallback until v1.0; rename now, before T4.0):
- **Names:** product "LazyLlama"; GitHub repo `saltless-bruh/lazyllama.cpp`; Cargo package and binary `lazyllama` (DEC-15: "One binary, `lazyllama` … A `lazyllamad` alias MAY be added"); every product-owned path, file prefix, env var and unit replaces `saltnitor`/`SALTNITOR` with `lazyllama`/`LAZYLLAMA` (`~/.config/lazyllama/config.toml`, `$XDG_RUNTIME_DIR/lazyllama/{lazyllama.sock,admin.token,daemon.lock}`, `$XDG_STATE_HOME/lazyllama/…`, `LAZYLLAMA_CONTROL_TOKEN`, `lazyllama.service`, `lazyllama-system.service`); spec ID `lazyllama-vnext`. The rename is applied to `requirements.md` and `tasks.md` text in place, mechanically; no AC changes meaning.
- **Kept as written (history):** Appendix I rows, CHANGE_REQUESTS entries, gate evidence, CHANGELOG entries of released versions, tags v0.1.0–v0.3.0, BD-* descriptions and baseline references (`saltless-bruh/saltnitor @ c89f278`), and the source documents' file names under `sources/`.
- **REQ-MIG-008 — Old-name fallback** (MUST · P4 · task T4.20): AC1 Until v1.0, IF `~/.config/lazyllama/config.toml` does not exist and `~/.config/saltnitor/config.toml` does, THEN the config loader SHALL load the old file, write nothing, and log a deprecation warning naming both paths. (T) · AC2 Until v1.0, IF a `LAZYLLAMA_*` env var is unset and the matching `SALTNITOR_*` var is set, THEN the daemon and CLI SHALL use it and log a deprecation warning. (T) · AC3 Runtime files (`$XDG_RUNTIME_DIR/lazyllama/`) and new state SHALL use only the new names; history read from the old state dir SHALL be read-only. (T)
- **Task T4.20 — Rename to LazyLlama** (Reqs REQ-MIG-008; Depends none; before T4.0's tests are written): rename package, binary, paths, env vars, units, docs, examples, snapshots and tests; `examples/systemd/lazyllama*.service`; `docs/upgrade.md` lists the operator steps (rename the GitHub repo, reinstall, install the new unit, optionally move `~/.config/saltnitor`). Done when: no product-owned `saltnitor` name remains outside the kept-history list (a `git grep` check in `scripts/check-invariants.sh`), SV passes, and REQ-MIG-008 tests pass.
Impact: one decision reworded (DEC-15), one requirement added (REQ-MIG-008, no reuse), one task added (T4.20), text-only rename across the spec, CLAUDE.md and docs. Protected paths touched: spec, `tests/acceptance/` (binary name), snapshots (file names). The operator renames the GitHub repo and updates the live install; the agent does not touch the live system. Appendix I records r2.10.
Status: APPROVED (operator, 2026-12-11 — in session; applied as r2.10)

CR-16 · 2026-12-14 · affects: REQ-RT-008/AC1, fixture `tests/fixtures/runtimes/fake-a/help.txt` (protected) · found in: T4.9
Problem: REQ-RT-008/AC1 says validation SHALL check every typed param against the capabilities and the `--help` flag set. The protected test `g4_migrated_config_generates_a_preset_equal_to_the_original_ini` (T4.0) migrates `tests/fixtures/router/known-good.ini` onto the runtime described by `tests/fixtures/runtimes/fake-a/help.txt`. That help text has no `--ubatch-size` line (`grep -c ubatch` → 0), while known-good.ini sets `ubatch-size` and the real upstream help (`tests/fixtures/runtimes/upstream/8cef8201a/help.txt`) lists it. A strict check makes the protected test fail. T4.9 (commit 270ccdf) therefore refuses a typed param without a capability only when help lists its flag as removed; `extra_args` stay strict.
Proposal (agent recommends A):
- **A.** Keep REQ-RT-008/AC1 as written. Add the missing `--ubatch-size` line (copied from the upstream capture) to `fake-a/help.txt` with a `Protected-change:` trailer; make the T4.9 typed-param check strict.
- **B.** Reword REQ-RT-008/AC1: typed params are checked against capabilities and the removed-args list; only `extra_args` are checked against the full help flag set. No fixture change.
Impact: A — one protected fixture line, stricter validation (matches INV-03). B — one AC reworded; a typed param whose flag a fork lacks reaches argv and fails at runtime start instead of validation.
Status: APPROVED (operator, 2026-12-14 — in session; option A; applied as r2.11)

CR-17 · 2026-12-14 · affects: REQ-PROF-010/AC1, REQ-PRX-014/AC2 · found in: T4.9
Problem: REQ-PROF-010/AC1 makes a profile with a missing model file unavailable, and REQ-PRX-014/AC2 omits it from `/v1/models`. The protected P1 test `g1_auth::a_valid_bearer_is_accepted` expects `/v1/models` to list profile A with a missing `a.gguf`, under a v1 config with `router_base` (external mode: the operator's router owns the model files, possibly with paths LazyLlama cannot resolve). REQ-MIG-007 requires preserved behavior. T4.9 skips the model-file check when `router_ini`/`router_base` is set; no AC states that condition.
Proposal (agent recommends A):
- **A.** Add to REQ-PROF-010/AC1: "This check applies to profiles whose runtime LazyLlama manages; in external mode (`router_ini`/`router_base` set) model files are not judged." Applied wording (r2.11): "in external mode (no managed runtime: `llama_server` unset, so the operator's router owns the model files)" — a managed runtime that reads a v1 `router_ini` still has its model files judged. No test change.
- **B.** Keep the ACs; amend the protected G1 test fixture to create `a.gguf` with GGUF magic.
Impact: A — one AC clarified; external-mode users see unchanged `/v1/models`. B — one protected test edited; external-mode profiles disappear when LazyLlama cannot see the file the external router loads.
Status: APPROVED (operator, 2026-12-14 — in session; option A; applied as r2.11)

CR-18 · 2026-12-26 · affects: OQ-02, DEC-17 · found in: T4.13
Problem: OQ-02 lists Codacus names from the `perf` README. The operator's capture of build 27c54b4bb (`tests/fixtures/runtimes/codacus/27c54b4bb/`) now decides them (REQ-RT-005, REQ-MOE-011). Line numbers are of `llama-server.help.txt`.
Confirmed:
- `--moe-cache-slots N`, "number of routed experts per layer to keep resident in GPU memory", default 0 = disabled (lines 140-142). Unit: slots per layer. Env `LLAMA_ARG_MOE_CACHE_SLOTS`.
- `--moe-cache-profile FNAME`, "routing profile CSV (from llama-moe-trace)" (lines 137-139).
- `--sched-async-cpu, --no-sched-async-cpu`, "(default: true)" (lines 178-180).
- `--spec-type` lists `draft-mtp` (line 392).
- `--cache-type-k` and `--cache-type-v` list `turbo2, turbo3, turbo4` (lines 75-84; the draft types at 243-253).
- `llama-moe-trace` is an executable of the build (`llama-moe-trace.help.txt`). `llama-bench` takes `--sched-async-cpu <0|1>` (`llama-bench.help.txt` line 60) and has no `--version`.
Not in the captured help (that does not say they are not in the binary):
- `MOE_TRACE_OUT`: in none of the captured files. P8 (T8.4, REQ-MOE-003/AC1) needs the trace invocation confirmed by another capture.
- `GGML_CUDA_REGISTER_HOST`, `GGML_SCHED_PREFETCH_EXPERTS`: no captured file lists them. `host_register_env` and `expert_prefetch_env` are still decided by the scan of the runtime's files (`probe:binary`).
- `--moe-cache` (the MiB spelling of DEC-17): not in this build. The matcher stays as the second variant.
Proposal: rewrite OQ-02 to say which names the capture confirms and which are open (`MOE_TRACE_OUT`, the two env names). No AC changes.
Status: APPROVED (operator, 2026-12-27 — in session; applied as r2.12)

CR-19 · 2026-12-27 · affects: Appendix B (`RUNTIME_UNHEALTHY`), REQ-PRX-021 · found in: T4.19
- **Problem:** Appendix B maps `RUNTIME_UNHEALTHY` to HTTP 502. The T4.19 brief and design §8 give
  503 `RUNTIME_UNHEALTHY` for a configured helper that is not ready (no upstream was asked).
- **As implemented:** 503 for that one case (`src/proxy/helper_routes.rs`); a failed connection to
  a helper is 502, as for chat.
- **Proposal:** add "503: a helper that is not ready" to the Appendix B row. Or change the route to
  502 (one line and one test).
- **Impact:** the status code of one answer. No requirement was edited.
Status: APPROVED (operator, 2026-12-28 — in session; option A, keep 503; applied as r2.13)

CR-20 · 2026-12-27 · affects: §6 parameters, REQ-PRX-010, REQ-PRX-017, REQ-SEC (new limits) · found in: Phase 4 security review
- **Problem:** three resource limits are missing, and no requirement orders them.
  1. The loopback listener has no limit on connections and no time limit for the request head
     (`src/daemon/mod.rs`, `axum::serve`). A local user without a key can use all file descriptors.
  2. The number of request bodies in memory is not limited (`src/proxy/openai.rs`, `h_chat`). A
     client with a key can use all RAM while requests wait for a model load.
  3. A client that stops reading its answer keeps its request active without a limit
     (`src/proxy/body_guard.rs`, `relay`). The next change without `--force` then blocks all model
     requests.
- **Proposal:** add four §6 defaults as constants, not config keys: 256 connections, 10 s for the
  request head, 256 MiB of buffered bodies in total (503 above it), 300 s without progress for a
  client that does not read. Or accept the risk for a loopback service and record it.
- **Impact:** a client that is above a limit is refused or closed. A paused client loses its answer
  after 300 s.
Status: APPROVED (operator, 2026-12-28 — in session; the four constants; applied as r2.13, implementation follows)

CR-21 · 2026-12-28 · affects: §6 parameters, Appendix B (`REQUEST_INVALID`), REQ-PRX-017 · found in: review of the CR-20 limits
- **Problem:** the limit on buffered request bodies (CR-20) has no time limit beside it. Eight clients with a key that each send almost 32 MiB and then stop hold the whole 256 MiB. Every other chat and helper request then gets 503 `MODEL_BUSY` until they disconnect.
- **Proposal:** one more constant: a request body that sends no data for 30 s is ended with 400 `REQUEST_INVALID`, and its memory is released. A slow upload that still sends data is never ended.
- **Impact:** a client that stops for 30 s in an upload must send the request again.
Status: APPROVED (operator, 2026-12-28 — in session; applied as r2.14, implementation follows)

CR-22 · 2026-12-28 · affects: §6 parameters, REQ-PRX-010 · found in: review of the CR-20 limits
- **Problem:** the 10 s limit for a request head also closes a kept-alive connection that waits between two requests. A client with a connection pool that sends its next request at the moment of the close loses that request. This was not tested with a real coding client.
- **Proposal:** a separate constant of 120 s for a connection that is idle between requests. The 10 s stay for a new connection and for a request that has started.
- **Impact:** an idle connection can hold one of the 256 places for 120 s, not 10 s. The race stays possible, but much less likely.
Status: APPROVED (operator, 2026-12-28 — in session; applied as r2.14, implementation follows)

CR-23 · 2026-12-29 · affects: REQ-DMN-012/AC1 · found in: G4 gate verification (G4-fix-1 item 8)
- **Problem:** a default runtime without `native_router` does not start with the daemon (0 starts, chat 502, `DEGRADED`), also with `daemon.preload_profile` set: a single-model server needs a profile to start. The proposed rule "without `preload_profile`, start it with its profile when it has exactly one served profile" contradicts AC1 ("otherwise models load on the first request"), because a start of such a runtime loads the model. A request does not start it either, so AC1 does not hold for this kind of runtime today.
- **Proposal:** amend AC1: a default runtime without `native_router` starts with the `preload_profile` of that runtime, else with its only served profile, else not; `runtime use <id>` and `service start` pick the profile in the same way. The other choice is to keep AC1 and make a request start the runtime.
- **Impact:** with the amendment, one model is loaded at daemon start without `preload_profile`, and `startup_residency` must say which happened (AC2). Until the decision, `profile apply <id>` after each daemon start is needed.
Status: WITHDRAWN
AC1 is kept: a request starts the runtime (G4-fix-1 item 8, ordered by the coordinator).

CR-24 · 2026-12-29 · affects: REQ-DMN-012, REQ-RT-010, REQ-TUI-013 (admin API, additive) · found in: G4 gate verification (G4-fix-1 item 21)
- **Problem:** a preview (or a TUI prompt) and the change that it confirms are two requests. A stop between the two was undone by the change. A client cannot close this window alone: the status shows no difference between a runtime that was stopped before and one that was stopped again.
- **Proposal:** an optional field `stop_mark` on the change requests, and the same value in the `dry_run` answers and in `GET /admin/requests` (with `stopped`). A mark older than a stop is refused with 409 `PROCESS_CHANGED`.
- **Impact:** additive fields only. A request without the field behaves as before. No requirement text changes.
Status: APPROVED (operator, 2026-12-29)

CR-25 · 2026-12-29 · affects: REQ-CFG-003/AC2, REQ-CFG-006/AC1, REQ-SEC-002/AC2, REQ-PROF-009/AC1, Appendix B (`PROCESS_CHANGED`) · found in: G4 gate verification
- **Problem:** the independent verification found four places where the text and the approved behavior are not the same. (1) REQ-CFG-003/AC2 asks for the value found in each diagnostic, INV-16 forbids secrets in logs. (2) "Non-loopback listener with auth disabled" (REQ-CFG-006/AC1, REQ-SEC-002/AC2) cannot be tested before a non-loopback listener exists (T9.1, T9.2), and "Done when" of T9.2 does not name it. (3) The model hash of REQ-PROF-009/AC1 needs the hash cache of P5 (T5.5, T5.7). (4) `PROCESS_CHANGED` is also the answer to an outdated `stop_mark` (CR-24).
- **Proposal:** (1) add to AC2: "A value that can be a secret (by its key, its table or its form) is replaced by its type and `(value not shown)`." (2) Add to "Done when" of T9.2: a config with a non-loopback listener and `require_auth = false` gives `CONFIG_INVALID`. (3) Add to T5.7: the model hash is in the resolved profile and in `resolved_hash`; until then it is `null` with a reason. (4) Appendix B: "PID identity mismatch, or a change that was confirmed before a stop".
- **Impact:** text only. The code does (1), (3, `null` with a reason) and (4) now. The two spec files stay unchanged until the approval.
Status: APPROVED (operator, 2026-12-29 — in session; applied as r2.15)

CR-26 · 2026-12-30 · affects: REQ-ORC-005/AC1, AC2, AC5, REQ-ORC-006/AC1, REQ-ORC-007/AC1 · found in: Phase 5 design
- **Problem:** AC2 refuses a profile when predicted RAM is above allocatable RAM, and ORC-007 counts all CPU weights as RAM. On the reference host profile `B` has 19 641 MiB of CPU weights and about 16 100 MiB are allocatable, so it would be refused, but it loaded and answered on the same day. The weights are memory-mapped: Linux can drop these pages and read them again. AC1 also leaves out RssShmem of the outgoing runtime, which is freed and is not in `MemAvailable`.
- **Proposal:** split predicted RAM into *fixed* (anonymous and shared memory, and weights that are locked, pinned or not mapped) and *mapped*. Refuse only when fixed RAM is above allocatable RAM. When only fixed + mapped is above it, admit with risk HIGH and the warning `mapped_weights_exceed_ram`. In AC1, `runtime_tree_RssAnon` becomes `runtime_tree_RssAnon + RssShmem`.
- **Impact:** a model can load and be slow when RAM is short. The VRAM rule does not change.
Status: OPEN (direction chosen by the operator, 2026-12-30 — in session; the text waits for the approval of the Phase 5 design)

CR-27 · 2026-12-30 · affects: REQ-CLI-001/AC1, REQ-ORC-012, REQ-ORC-014, T5.7 (admin API and config keys, additive) · found in: Phase 5 design
- **Problem:** ORC-014 sets `stable` only after the validation workload, but no P5 command starts that workload. `runtime validate` is a smoke test of a build, and `tune capacity` comes in P8.
- **Proposal:** `lazyllama profile validate <id> [--force] [--force-oracle]` and `POST /admin/profile/validate`; config keys `tuner.validation_sequence` and `profiles.<id>.validation_sequence`. `--force` cancels the active streams, as in the other commands; `--force-oracle` overrides the oracle, also for `profile apply`.
- **Impact:** other requests wait while the sequence runs, and the profile stays resident after it.
Status: OPEN (direction chosen by the operator, 2026-12-30 — in session; the text waits for the approval of the Phase 5 design)

CR-28 · 2026-12-30 · affects: REQ-MIG-002, REQ-MIG-007/AC2, INV-18 (`/v1/status` legacy fields) · found in: G1 and G4 ledgers, Phase 5 design
- **Problem:** `vram_used_gb`, `vram_total_gb` and `ram_free_gb` are 0.0 on a host where they cannot be read (INV-18), and a characterization test asks for a number in each of them.
- **Proposal:** the keys stay; a value that is not measured is `null`. The test gets its numbers from the replay provider and a second test covers `null`.
- **Impact:** a client that expects a number on a host without a readable GPU gets `null`.
Status: OPEN

CR-29 · 2026-12-30 · affects: REQ-ORC-016/AC1, REQ-ORC-007/AC1, REQ-ORC-002/AC1, REQ-ORC-004, REQ-ORC-013, §6 parameters · found in: Phase 5 design
- **Problem:** (1) ORC-016 subtracts the RSS of running helpers from a value based on `MemAvailable`, which is already reduced by it, so it counts twice. (2) ORC-007 calculates KV with "ctx × parallel"; llama.cpp divides or shares one total context between the slots. Measured: 131 072 tokens with 4 slots need 2 176 MiB of KV by calculation and the whole process has 8 966 MiB; four times the KV would be 8 704 MiB for KV alone. (3) ORC-002 lists registry params only; an untyped argument in `extra_args` or a configured variable can change memory use without a new hash. (4) ORC-007 asks for a conservative default overhead, but §6 has no value. (5) With the operator's `router_ini` or in external mode, the running settings are not the ones of the TOML profile, so a config hash could give a wrong peak as `EXACT_OBSERVED`.
- **Proposal:** (1) subtract only `max(0, estimate − RSS)` of a helper that still starts. (2) "context total of the runtime", with `parallel` only for a per-slot context option. (3) add `extra_args` and the configured env to the hash. (4) `oracle.overhead_vram_mb` = 1 024 (measured remainder: 911 MiB, one model). (5) In these two modes: no config hash, no observation, no failure mark; tier `HEURISTIC` or `UNKNOWN`, marked as low confidence.
- **Impact:** a changed `extra_args` needs a new observation, also when the argument has no effect on memory. A user with `router_ini` or an external runtime gets exact predictions only after `config migrate` to managed mode.
Status: OPEN

CR-30 · 2026-12-30 · affects: REQ-TEL-005, REQ-TUI-003/AC1, REQ-PRX-015/AC2, §6 parameters (additive) · found in: OpenCode test of 2026-12-30
- **Problem:** all slots share one context. Two agent requests of 36 887 and 30 055 tokens exceeded 65 536; all running requests failed and the client retried without end. Nothing in LazyLlama shows this. The runtime also works on after a client leaves, and status then shows no active request while the GPU is busy.
- **Proposal:** `runtime_load` (slots, busy slots, context used and total, shared or not) in `/v1/status`, one line on F1, and a warning at `telemetry.context_warn_pct` = 90. Display only: no request is refused or changed.
- **Impact:** the daemon asks `/slots` while a request is active or a slot is busy.
Status: OPEN

CR-31 · 2026-12-30 · affects: REQ-BEN-002/AC1 (phase of the tables), REQ-TEL-001/AC2 · found in: Phase 5 design
- **Problem:** BEN-002/AC1 is first due in P5 and asks for all Appendix F tables; T7.1 creates them in P7. TEL-001/AC2 names a replay file without a format, and with NVML first the present test rigs (a fake `nvidia-smi` on `PATH`) would read the real GPU.
- **Proposal:** at G5 the AC covers migrations, WAL and the tables that P5 uses; T7.1 adds the others. The replay format is the one of the Phase 5 design §5.3. The documented variable `LAZYLLAMA_GPU_PROVIDER` has priority over `telemetry.gpu_provider`.
- **Impact:** text, and one new environment variable.
Status: OPEN
