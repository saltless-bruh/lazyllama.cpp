# Brief — G2 structural checks (T2.0)

You are the **independent author** of the Phase 2 gate checks. You will not implement Phase 2.
Read `CLAUDE.md`, then `docs/specs/vnext/tasks.md` (T2.0 and the "Gate G2" table), then these
requirements in `docs/specs/vnext/requirements.md`: REQ-ARCH-001, REQ-ARCH-004, REQ-ARCH-006,
REQ-ARCH-007, REQ-TST-007, REQ-TST-012, REQ-TST-016, and §6 parameters `arch.main_rs_max_lines`
and `arch.fn_max_lines`.

Phase 2 moves code out of `src/main.rs` (≈1 150 lines), `src/ui.rs`, `src/app.rs` and
`src/control_api.rs` into modules. Behavior must not change. Your checks are the oracle that
decides whether it changed.

**The baseline is the tag `v0.2.0`** (G1 PASSED). Compare against it, not against `master`.

## What to prove

1. **Thin `main.rs`** (REQ-ARCH-001/AC1, gate row 2): `src/main.rs` has at most 150 lines.
2. **Function-size limit in force** (REQ-ARCH-004/AC1, gate row 2): `clippy.toml` sets
   `too-many-lines-threshold = 100`, and `clippy::too_many_lines` is denied for non-test code.
   Prove the lint is *enforced*, not just configured: a check that runs clippy over the
   library and binary targets (not tests) with the lint at deny and requires success. Test code
   is exempt.
3. **Behavior preserved** (REQ-ARCH-007/AC1, REQ-TST-007, gate row 3): a script that compares
   `v0.2.0` with `HEAD` and fails on any of these:
   - a test that existed at `v0.2.0` is missing at `HEAD`;
   - a test's normalized body differs (an assertion, an expected value, a literal, a call);
   - a test's attributes differ (`#[ignore]` added, `#[should_panic]` changed, `#[test]` →
     something else, a `cfg` that stops it compiling in);
   - a snapshot file under `src/snapshots/` (or any `**/snapshots/*.snap`) changed bytes,
     was renamed, or disappeared.

   And it must **accept** these, because Phase 2 does them on purpose:
   - a test moving to a different file or module (almost every inline `#[cfg(test)] mod tests`
     moves);
   - changed `use` lines, inside or outside a test body;
   - a changed module path inside a test body, e.g. `crate::ui::render(…)` →
     `crate::tui::render(…)` or `saltnitor::control_api::X` → `saltnitor::proxy::X`
     (normalize a path to its last segment, or an equivalent rule you document);
   - formatting-only differences (whitespace, line breaks, comments);
   - tests that are new at `HEAD`: list them in the output, don't fail on them.

   **Test identity:** a test is identified by its bare function name, not its module path,
   because nearly every module moves. A test name that appears twice, at `v0.2.0` or at `HEAD`,
   is an error the script reports. Scope: every `#[test]`, `#[tokio::test]` and
   `proptest!` test in `src/**`, `tests/**` and `tools/fake-llama-server/**`.

   **Snapshots** keep their exact file names: insta derives a snapshot's file name from the
   test's module path, and the implementers are required to pin the old names. Do not assume
   the snapshot tests stay in `src/ui.rs`.
4. **The diff script can fail** (REQ-TST-015 spirit): a self-test that builds small before/after
   trees and shows the script rejects each forbidden change listed above (one case per bullet)
   and accepts each allowed one. Put it where `python3 -m unittest discover -s
   docs/specs/vnext/tools` runs it (CI already runs that command).
5. **Traceability** (gate row 5): `spec_lint.py --tests --phase P2`.
6. **Async discipline** (gate row 4) is inspection plus grep. Optionally add an automated
   grep row: no `std::process::Command` under `src/telemetry/`, no `sh -c` with a formatted
   string anywhere in `src/` (REQ-ARCH-006/AC2). Rows you can't automate are `MANUAL`.

## Harness facts
- The acceptance target exists: `tests/acceptance/main.rs` (`[[test]] name = "acceptance"`,
  `test = false`), one module per gate file. Add `g2_structure.rs` as a module there.
  Read repository files relative to `env!("CARGO_MANIFEST_DIR")`.
- `scripts/gate.sh` has `gate_g0` and `gate_g1`; add `gate_g2` in the same style (`run_row`,
  `add_row … MANUAL`), with the G2 rows from `tasks.md`, plus `D1` and `V` as `MANUAL`.
  Wire `G2)` into the `case`.
- `clippy.toml` already has `too-many-lines-threshold = 100`. `Cargo.toml` has
  `[lints] workspace = true`.
- Python tooling lives in `docs/specs/vnext/tools/` next to `spec_lint.py`; the diff script
  belongs there (protected path) or inside `scripts/gate.sh`.

## Rules
- Files: `tests/acceptance/g2_structure.rs`, `tests/acceptance/main.rs` (module line),
  `scripts/gate.sh` (`gate_g2`), the diff script and its self-test under
  `docs/specs/vnext/tools/`, `tests/acceptance/README.md` (a "G2 red run" section). Do not
  touch `src/`, `clippy.toml` or `Cargo.toml` `[lints]`.
- Every test carries `/// Verifies: REQ-…/ACn`.
- **Expected red run** at the current head: the `main.rs` check fails (≈1 150 > 150) and the
  enforced-lint check fails on current functions (`main()` alone is ≈850 lines). The diff
  script passes at the current head (nothing has moved yet) and its self-test passes. Record
  the output, with the reason for each red row, in the README under "G2 red run".
- Work on a branch `p2/acceptance`, commit with a `Protected-change:` trailer, open a PR into
  `vnext`. The operator reviews and merges it.
