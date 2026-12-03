# Phase 2 — Module Extraction: Implementation Design

- **Date:** 2026-11-06 · **Spec:** `saltnitor-vnext` r2.5 · **Phase:** P2 (tasks T2.0–T2.10, gate G2)
- **Entry state:** G1 PASSED (signed 2026-10-09), `v0.2.0` tagged, `master` = `vnext` = `84c7fbc`
- **Status:** APPROVED by the operator (laz, 2026-12-03), including CR-11 (§8)

This document says *how* Phase 2 is carried out. *What* Phase 2 must achieve is fixed by the Phase 2
block of `docs/specs/vnext/tasks.md` and the requirements it cites. Where the two disagree the spec
wins, except for CR-11 (§8), which the operator approves together with this document.

---

## 1. Intent — why this phase exists

The operator's words: `main.rs` is so long that while debugging or fixing code it is easy to delete the
wrong line and break the system, and without careful organization the code is hard to maintain. The
concrete case: finding the hot-swap key handling meant scrolling through `main.rs` "forever".

**Success means:** to fix one thing you open one small, obviously named place. When you fix the hot-swap
screen you open one folder. When you fix what hot-swap does you open one file. CI stops code that
reaches across the boundary, and it stops any file from growing back into a monolith.

Behavior does not change. Every test, expected value and snapshot from G1 stays as it is (REQ-ARCH-007).

## 2. Goals, non-goals, anti-goals

**Goals**
1. `src/main.rs` ≤ 150 lines: CLI parsing, start-up, hand-off (REQ-ARCH-001).
2. No function longer than 100 lines (clippy `too_many_lines`, REQ-ARCH-004).
3. Each TUI screen is a self-contained folder holding its keys, its panel, and its state.
4. The work the screens trigger lives in modules with no UI code, so the P3 daemon can reuse it.
5. G2 passes with the operator's verdict.

**Non-goals** (spec, "Out of scope"): new features, renamed config keys, changed routes. No `daemon/`,
`runtime/` backend, `scheduler/` or `benchmark/` modules. Those arrive in their own phases.

**Anti-goals** (from the operator) — the phase fails even if every check is green when:
- **Vague or catch-all names** appear: `utils.rs`, `helpers.rs`, `common.rs`, `misc.rs`, `manager.rs`.
- **The monolith comes back in pieces**: one 1,150-line file becomes several 600-line files.
The guards in §5 exist to prevent both.

## 3. Constraints

- No test assertion, expected value or snapshot changes (REQ-ARCH-007). Tests may move between files
  and their `use` lines may change. The T2.0 diff script is the judge.
- **The 13 insta snapshot files stay byte-identical, under their current names.** insta names a
  snapshot file `<module>__<name>.snap` from the test's module path (`saltnitor__ui__tests__<name>.snap`).
  The snapshot tests therefore stay in `src/ui.rs`, byte-for-byte, as module `crate::ui::tests`.
  `src/ui.rs` keeps only a doc line saying why, plus private `use` lines that bring the rendering
  code from `crate::tui` into scope for the tests' `use super::*`. *Amended 2026-12-03 while
  planning:* the earlier preference for `insta::with_settings!` is dropped. Wrapping an assertion
  in it changes the test body, which REQ-ARCH-007 and the T2.0 diff forbid. Do not regenerate or
  rename `.snap` files.
- **`App`'s public surface is frozen.** `tests/process_selection.rs` and the snapshot fixture read and
  write `App`'s public fields directly (`app.sys_proc_state`, `app.console_history`, …), and they call
  `App::new(…)`, `set_processes` and `move_proc_cursor`. Changing those paths would edit test bodies,
  which REQ-ARCH-007 forbids. So `App` stays one struct with the same public fields, methods and
  constructor. It moves to `tui/state.rs` and is re-exported at `saltnitor::app::App`. "Each screen owns
  its state" applies only to state no test touches. Regrouping `App`'s fields waits for a later phase
  that is allowed to change tests.
- Protected files (`tests/acceptance/`, `tests/fixtures/`, `scripts/gate.sh`, `CODEOWNERS`, snapshots,
  `docs/specs/**`) change only with a `Protected-change:` trailer and operator approval.
- New crates follow REQ-ARCH-008: maintained, permissively licensed, allowed by `deny.toml`, and
  justified in the commit message. T2.9 names `thiserror`. It is already in `Cargo.lock` transitively,
  so T2.9 adds it as a direct dependency at the 2.x version the lock already holds, with a
  justification line in the commit. No CR is needed (design call). Any other new crate stops for the
  operator (CLAUDE.md §8).
- Every rule in `CLAUDE.md` §6–§8 still applies. The live system stays read-only.

## 4. The module layout (decided)

The operator chose a **folder per screen**. This is ratatui's documented component architecture: each
component owns its state, key handling and drawing, and reports what the user wants as an Action. A
single shared Action list makes everything the TUI can cause readable in one file.

```
src/
 ├ main.rs                ≤150 lines: parse flags, start, hand off
 ├ lib.rs
 ├ tui/
 │  ├ mod.rs              the event loop: draw, read a key, route it to the active mode
 │  ├ action.rs           enum Action — every request a screen can make, one list
 │  ├ dispatch.rs         match Action → call the work modules  (the only tui file allowed to)
 │  ├ state.rs            state shared by every screen (telemetry snapshot, log lines)
 │  ├ widgets/            drawing pieces used by more than one screen (gauges, tables)
 │  └ modes/
 │     ├ dashboard/   {mod, keys, panel}.rs
 │     ├ hotswap/     {mod, keys, panel}.rs
 │     ├ tuner/       {mod, keys, panel}.rs
 │     ├ inspectors/  {mod, keys, panel}.rs     GPU and CPU process panes
 │     ├ console/     {mod, keys, panel}.rs     interrogator
 │     ├ help/        {mod, keys, panel}.rs
 │     └ search/      {mod, keys, panel}.rs
 ├ config/   {mod, schema, loader, validation}.rs           (T2.2)
 ├ proxy/    {mod, routes, auth, streaming, openai, health}.rs (T2.3)
 ├ model/    oracle.rs, hotswap.rs, interrogate.rs          (T2.3; see below)
 ├ telemetry/{mod, system, gpu, nvidia_smi}.rs              (T2.4)
 ├ service/  {mod, systemd, journal}.rs, tuner_apply.rs     (T2.5)
 ├ process/  (T2.6, from src/process.rs and src/proc_keys.rs's non-UI half)
 └ error.rs or error/                                       (T2.9)
```

**How one key press flows:**

```
 key ─▶ tui/mod.rs ─▶ modes/hotswap/keys.rs ─▶ Some(Action::HotSwap(model))
                                                     │
                       tui/dispatch.rs  ◀────────────┘
                             │  match action
                             ▼
                       model/hotswap.rs  ─▶ oracle check ─▶ ensure ─▶ router :8080
                             │
                       Event back on the existing mpsc channel ─▶ state ─▶ panel redraws
```

**Placement calls made in the design** (the operator can override them):
- Hot-swap logic (`src/hotswap.rs`) → `model/hotswap.rs`, because it is model loading through the oracle.
- The interrogator's router client (`src/interrogate.rs`) → `model/interrogate.rs`. Its screen is `modes/console/`.
- Tuner apply (router.ini rewrite and service restart, `upsert_ini_section`) → `service/tuner_apply.rs`.
- `check_dependencies()` (preflight) → `service/preflight.rs`.
- `src/proc_keys.rs` key classification → `tui/modes/inspectors/keys.rs`. It is UI code. Its public
  path is used by `tests/proc_keys.rs`, so keep a re-export at the old path if the test imports it.
- **Start-up and the background tasks** → `src/startup.rs` (non-UI). It loads config, runs preflight,
  creates the `Event` channel, and spawns the key poller, hardware poller, journal follower, models
  poller, port audit and control API. Each spawn calls into its own module, for example
  `telemetry::spawn_hw_poller(tx)`. Then it hands the receiver to `tui::run`. `main.rs` parses flags and
  calls `startup::run(args)`. The terminal is set up and torn down inside `tui::run`. This keeps the
  dependency direction one way, `startup → {telemetry, service, proxy, tui}`, and nothing depends back
  on `startup`.
- `src/events.rs` (the `Event` enum) stays top level. Pollers outside the TUI send it, and seven tests
  import it.
- `start_terminate`, `ask_kill`, `confirm_kill` → `tui/dispatch.rs`. `profile_metas` → `model/`.
- The existing `Event` channel stays the only way state reaches the UI (CLAUDE.md §4).
- **Re-export shims.** Each old top-level module that a test imports (`app`, `auth`, `control_api`,
  `gpu`, `hotswap`, `interrogate`, `proc_keys`, `proxy_stream`, `systemctl`; `events` stays a real module)
  becomes a one-line `pub use` file. Its first line is a comment naming the new location, so it points
  you to the right place instead of hiding code. Shims are permanent until a phase that may edit
  tests removes them. They count toward no structural limit.
- Any old top-level module path that integration tests import keeps a `pub use` re-export, so that only
  `use` lines change. Re-export shims are removed only if no test imports them.

**Left to the builder:** the exact split of `src/ui.rs`, `src/app.rs` and `src/control_api.rs` across
the folders above, the names of private helpers, and whether `widgets/` is needed at all. All of these
must respect §5.

## 5. Guards in CI (decided)

New rules added to `scripts/check-invariants.sh`. That script is not protected. It runs in CI already,
and it has a ratchet baseline that may only shrink.

| Rule | What fails | When it turns on |
|---|---|---|
| `tui-boundary` | Any file under `src/tui/` except `dispatch.rs` that imports or calls the HTTP client (`reqwest`), process spawning (`std::process::Command`, `tokio::process`), signals, or `crate::service` / `crate::process` / `crate::model` work functions | T2.1, with an empty `tui/`, so it holds from the first file moved in |
| `file-size` | A `src/**/*.rs` file with more than **400 lines** before its `#[cfg(test)]` module (test modules don't count) | T2.1. Today's oversized files go in the ratchet baseline. The baseline must be empty by T2.8 |
| `vague-name` | A file or module named `utils`, `util`, `helpers`, `helper`, `common`, `misc`, `manager`, `stuff`, or `shared` | T2.1 |

**How the rules are read** (design calls):
- `tui-boundary` bans the *I/O* outright, meaning `reqwest`, process spawning and signal calls anywhere
  under `src/tui/` except `dispatch.rs`. It also bans calls into a named list of side-effect functions:
  `process::terminate`/`kill`, the `service` restart and journal functions, `model::hotswap` and
  `model::interrogate` entry points, and `ensure`. Importing *types* such as `process::ProcessInfo`
  and `process::Target` is allowed, because panels have to display them. The rule is a regex over
  identifiers, so the function list lives in the script next to the rule.
- `file-size` baseline entries are keyed at line 1 (`file-size<TAB>src/ui.rs:1`), so the key stays
  stable while the file shrinks. Files named `tests.rs` (test modules split into their own file)
  are exempt. A file can shrink while still over the cap without churning the baseline. The entry is
  removed when the file drops under 400 lines or disappears. The count is every line before the
  file's first column-0 `#[cfg(test)]`. clippy's `items_after_test_module` already keeps test modules
  at the end of a file. A file with no test module counts in full.
- clippy's `too_many_lines` at 100 applies to non-test code (REQ-ARCH-004). Test functions that exceed
  it carry an `#[allow(clippy::too_many_lines)]` with a reason. The acceptance target and
  `tools/fake-llama-server` are out of scope.

The 400-line cap and the banned-name list are design calls, not spec numbers. They stay out of `src/`
(INV-04 is about tuning numbers, not lint limits), and they live in the script.

These rules are separate from the G2 structural checks that T2.0's independent author writes into
`scripts/gate.sh`. Those are the oracle. These are the operator's extra guard rails.

## 6. How the work runs

```
 this session                          fresh session (T2.0)                operator
 ────────────                          ────────────────────                ────────
 design approved ── file CR-11 ─────────────────────────────────────────▶ approve
 write T2.0 brief ────▶ reads brief + spec only
                        writes tests/acceptance/g2_structure.rs,
                        G2 rows in gate.sh, the behavior-diff script,
                        records the red run, opens PR into vnext ──────▶ review + merge
 plan T2.1–T2.10 (SPARC hand-off, then plan)
 execute: one task → one subagent → review → commit → push → CI green
 G2: gate.sh G2 → diff script vs 84c7fbc → D1 smoke with the fake runtime
     → fresh verifier re-runs the G1 falsification set ──────────────────▶ verdict
```

- **T2.0 is written by a fresh session** that implements nothing in P2 (REQ-TST-012), from a
  behavior-only brief, the same way T1.0 was. The brief must tell it about the snapshot-name constraint
  in §3. Its diff script must accept tests moving between files and changed `use` lines, and must
  reject any change to a test name, a normalized test body, or snapshot content. The brief tells it
  to identify a test by its bare function name plus the attributes on it, not by module path, since
  nearly every inline test module moves. It must also treat a name that appears twice as an error.
  In return, implementers must not create duplicate test names when they split files (design call).
- **Implementation** follows the Phase 1 pattern. One task per subagent, Sonnet or Haiku only, never
  Opus or larger models (operator rule). A reviewer checks each task before the next starts, and
  every task ends with `cargo test --all --locked` green and an unchanged snapshot directory.
- **Order** is the spec's: T2.1 → T2.2 → … → T2.8, then T2.9 and T2.10. T2.9 depends on T2.7 and can run
  after T2.8. Each move is a pure move first: cut, paste, fix paths, run tests. Renames and splits come
  in the same task only after the move is green.
- **Verification per task:** Standard Verification (CLAUDE.md §3), `scripts/check-invariants.sh`,
  `git diff --stat -- src/snapshots` empty, and the T2.0 diff script once it exists.

## 7. Gate G2

Run as written in `tasks.md`, plus:
- **D1 smoke** (operator, `[HUMAN]`): run the TUI against `fake-llama-server` with a temporary
  `router_ini`. Exercise hot-swap, tuner apply and an interrogator stream. Each must behave as at G1.
- **Falsification:** a fresh verifier re-runs the G1 claim set against the P2 head. The claim is
  "behavior is unchanged from v0.2".
- The verdict is written only by the operator.

## 8. CR-11 — TUI tree (to file before T2.7)

`CR-11 · 2026-11-06 · affects: T2.7 Files · found in: P2 design`

- **Problem:** T2.7's Files field names `src/tui/screens/*` and `src/tui/widgets/*`. That layout is
  split by layer: every screen's drawing in one place, every screen's keys in another. The operator
  wants one folder per screen holding its keys, panel and state. REQ-ARCH-003/AC1 already allows the
  tree to differ ("The exact tree may differ").
- **Proposal:** change T2.7 Files to `src/tui/{mod,action,dispatch,state}.rs`, `src/tui/modes/<mode>/*`
  and `src/tui/widgets/*`. The **Do** field is unchanged: one input handler per mode, returning actions.
- **Impact:** only T2.7's Files field. No requirement or acceptance criterion changes.

## 9. Open items carried from Phase 1

Not part of P2, listed so they aren't lost: `SECURITY.md` contact, the euid-under-`sudo` policy
(P1-D8), rotating the live `infer_bearer`, and the 80 deferred minors in `evidence/G1-ledger.md`. Any
minor that P2's moves touch is fixed only if the fix leaves behavior unchanged. Otherwise it stays
deferred.
