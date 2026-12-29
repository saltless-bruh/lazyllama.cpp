#!/usr/bin/env bash
# Run a gate's automated rows and print a PASS/FAIL table (REQ-TST-012; CODEOWNERS-protected).
#   scripts/gate.sh G0       run gate G0
#   scripts/gate.sh G1       run gate G1
#   scripts/gate.sh G2       run gate G2
#   scripts/gate.sh counts   per-suite test counts (source of evidence/test-baseline.txt)
# Manual rows are printed as MANUAL and are never passed by this script.
# No `-e`: a failing row must not stop the gate — every row runs and is reported.
set -uo pipefail
for cmd in git cargo python3; do
  command -v "$cmd" >/dev/null || { printf 'gate.sh: missing dependency %s\n' "$cmd" >&2; exit 2; }
done

ROOT="$(git rev-parse --show-toplevel)" || exit 2
cd "$ROOT" || exit 2
SPEC=docs/specs/vnext
TOOLS=$SPEC/tools
LOGDIR="$(mktemp -d)"
trap 'rm -rf "$LOGDIR"' EXIT
ROWS=()
FAILED=0

add_row() { ROWS+=("| $1 | $2 | $3 | $4 |"); if [[ $3 == FAIL ]]; then FAILED=1; fi; }

run_row() { # id, check, command...
  local id=$1 check=$2
  shift 2
  if "$@" >"$LOGDIR/$id.log" 2>&1; then add_row "$id" "$check" PASS "\`$*\`"
  else add_row "$id" "$check" FAIL "\`$*\` (log below)"; fi
}

suite_counts() {
  cargo test --workspace --locked -- --list 2>&1 | python3 -c '
import re, sys
suite = None
for line in sys.stdin:
    m = re.match(r"\s*Running (\S+(?: \S+)?) \(\S*/deps/(.+?)-[0-9a-f]+\)", line)
    if m:
        suite = f"{m.group(2)} {m.group(1)}"
        continue
    m = re.match(r"(\d+) tests?, \d+ benchmarks?$", line.strip())
    if m and suite:
        print(f"{suite}\t{m.group(1)}")
        suite = None
'
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_tests_and_counts() {
  cargo test --workspace --locked || return 1
  local base=$SPEC/evidence/test-baseline.txt
  if [[ ! -f $base ]]; then echo "no $base yet (T0.11)"; return 0; fi
  suite_counts >"$LOGDIR/counts.now"
  python3 - "$base" "$LOGDIR/counts.now" <<'PY'
import sys
def load(p):
    out = {}
    for line in open(p, encoding="utf-8"):
        if "\t" in line and not line.startswith("#"):
            name, n = line.rstrip("\n").split("\t")
            out[name] = int(n)
    return out
base, now = load(sys.argv[1]), load(sys.argv[2])
bad = [f"{s}: {now.get(s, 'missing')} < {n}" for s, n in base.items() if now.get(s, -1) < n]
print("\n".join(bad) or "suite counts >= baseline")
sys.exit(1 if bad else 0)
PY
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_no_behavior_change() {
  python3 - <<'PY'
import pathlib, subprocess, sys
base = "c89f278"
tracked = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", base, "src"], text=True).split()
bad = []
for f in tracked:
    old = subprocess.check_output(["git", "show", f"{base}:{f}"])
    new = pathlib.Path(f).read_bytes()
    tail = new[len(old):]
    if not new.startswith(old):
        bad.append(f"{f}: existing bytes changed")
    elif tail.strip() and not tail.lstrip().startswith(b"#[cfg(test)]"):
        bad.append(f"{f}: appended text is not a #[cfg(test)] module")
for f in subprocess.check_output(["git", "ls-files", "--cached", "--others", "--exclude-standard", "src"], text=True).split():
    if f not in tracked and not f.startswith("src/snapshots/"):
        bad.append(f"{f}: new file outside src/snapshots/")
print("\n".join(bad) or "only test modules and snapshots added under src/")
sys.exit(1 if bad else 0)
PY
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_fixtures_clean() {
  ! grep -rnE '/home/[a-z_][a-z0-9_-]*/|sk-[A-Za-z0-9]|Bearer [A-Za-z0-9]' tests/fixtures
}

protected_changes() { # since $1
  git diff --name-only "$1" HEAD -- docs/specs tests/acceptance tests/fixtures scripts/gate.sh \
      .github/CODEOWNERS ':(glob)**/snapshots/**' | while read -r f; do
    [[ $f == "$SPEC/PROGRESS.md" ]] && continue
    if [[ $f == "$SPEC/tasks.md" ]]; then
      # Count non-checkbox changed lines; grep -c reads all input (grep -q + pipefail would
      # SIGPIPE the upstream grep and wrongly skip tasks.md).
      local other
      other=$(git diff -U0 "$1" HEAD -- "$f" | grep -E '^[-+][^-+]' \
        | grep -cvE '^[-+][[:space:]]*- \[[ x!]\] ' || true)
      [[ $other -eq 0 ]] && continue
    fi
    echo "- $f"
  done
}

gate_g0() {
  run_row 1 "Characterization + snapshots; counts ≥ baseline" row_tests_and_counts
  run_row 2 "No behavior change under src/" row_no_behavior_change
  run_row 3 "Fake runtime" cargo test -p fake-llama-server --locked
  run_row 4a "Inventory + defect register complete" \
    bash -c "python3 $TOOLS/check_baseline_docs.py inventory && python3 $TOOLS/check_baseline_docs.py defects"
  run_row 4b "Fixtures sanitized (no home paths, tokens)" row_fixtures_clean
  add_row 4 "Inventory and defects review" MANUAL "review $SPEC/baseline/{BEHAVIOR,DEFECTS}.md"
  add_row 5 "Protection" MANUAL "CODEOWNERS present: $([[ -f .github/CODEOWNERS ]] && echo yes || echo NO); branch protection confirmed by operator"
  run_row 6 "Spec lint + traceability + self-test" \
    bash -c "python3 $TOOLS/spec_lint.py --tests --phase P0 && python3 -m unittest discover -s $TOOLS"
  add_row 7 "Smoke (TUI renders; /healthz 200) + R0/R1 vs baseline" MANUAL "see evidence/G0.md"
  add_row V "Independent verification and falsification" MANUAL "verifier ≠ implementer; rubric clean"
  PROTECTED_SINCE=c89f278
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_invariants_clean() {
  [[ -x scripts/check-invariants.sh ]] || { echo "scripts/check-invariants.sh missing (T1.5)"; return 1; }
  scripts/check-invariants.sh || return 1
  if [[ -s scripts/invariants-baseline.txt ]]; then
    echo "scripts/invariants-baseline.txt is not empty:"; cat scripts/invariants-baseline.txt; return 1
  fi
  echo "invariant scan passes and the baseline is empty"
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_repo_hygiene() {
  local bad=0
  [[ -n $(git ls-files Cargo.lock) ]] || { echo "Cargo.lock is not tracked (T1.1)"; bad=1; }
  if grep -n "Cargo.lock" .gitignore; then echo ".gitignore still lists Cargo.lock (T1.1)"; bad=1; fi
  local leftovers
  leftovers=$(git ls-files .saltnitor_history crash_dump_20260511_163653.txt legacy.zip .vscode)
  [[ -z $leftovers ]] || { echo "artifacts still tracked (T1.2):"; echo "$leftovers"; bad=1; }
  [[ $bad -eq 0 ]] && echo "lockfile tracked, no stray artifacts"
  return "$bad"
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_tests_not_weakened() { # since $1 (CR-8, CR-10): a Protected-change: trailer is required on every commit that
  # CHANGES a protected test or snapshot (tests/acceptance, tests/fixtures, **/snapshots/**: any status) or
  # modifies/deletes/renames an existing file elsewhere under tests/. A commit that only ADDS its own
  # tests under tests/*.rs needs no trailer (CR-3 does not protect them).
  local since=$1 bad=0 c
  while read -r c; do
    [[ -n $c ]] || continue
    local needs=0
    while IFS=$'\t' read -r status path _; do
      [[ -n $status ]] || continue
      case "$path" in
        tests/acceptance/*|tests/fixtures/*|*/snapshots/*) needs=1 ;;
        tests/*) [[ ${status:0:1} == A ]] || needs=1 ;;
      esac
    done < <(git show --format= --name-status "$c" -- tests ':(glob)**/snapshots/**')
    if [[ $needs -eq 0 ]]; then
      echo "add  $(git show -s --format='%h %s' "$c") (adds its own tests only; no trailer required)"
    elif git show -s --format=%B "$c" | grep -q '^Protected-change:'; then
      echo "ok   $(git show -s --format='%h %s' "$c")"
    else
      echo "MISSING trailer: $(git show -s --format='%h %s' "$c")"; bad=1
    fi
  done < <(git log --format=%H "$since..HEAD" -- tests ':(glob)**/snapshots/**')
  git diff --stat "$since" HEAD -- tests ':(glob)**/snapshots/**'
  echo "# src/ commits touching assertions since $since (informational; operator judgement, CR-8):"
  git log --format='  %h %s' -G'assert' "$since..HEAD" -- src ':!src/snapshots'
  return "$bad"
}

gate_g1() {
  local g0=c155628   # G0 PASSED (PROGRESS.md 2026-09-29)
  add_row 1 "CI green" MANUAL "CI run on vnext HEAD: all jobs pass"
  run_row 2 "Acceptance suite (G1 tests from T1.0, unmodified)" cargo test --test acceptance --locked
  run_row 3 "Compositional scenario" cargo test --test acceptance --locked g1_compositional
  run_row 4 "Invariant scan + empty baseline" row_invariants_clean
  run_row 5 "Repository hygiene (T1.1/T1.2)" row_repo_hygiene
  run_row 6a "Tests not weakened: Protected-change trailer on every commit that changes a protected test/snapshot or an existing test (CR-10)" row_tests_not_weakened "$g0"
  add_row 6 "Tests not weakened" MANUAL "operator approves the row-6a list in evidence/G1.md (CR-8)"
  run_row 7 "Traceability" python3 "$TOOLS/spec_lint.py" --tests --phase P1
  add_row D1 "Real streaming" MANUAL "binary + fake runtime slow-stream; curl -N through :8765 with ts timestamps: chunks arrive incrementally"
  add_row D2 "Bad config" MANUAL "lazyllama --config bad.toml; echo \$? -> 2 and the full diagnostic"
  add_row D3 "Process terminate in TUI" MANUAL "terminate a dummy process by PID; X asks for confirmation"
  add_row V "Independent verification and falsification" MANUAL "verifier ≠ implementer; rubric clean; every listed claim NOT_FALSIFIED"
  PROTECTED_SINCE=$g0
}

# shellcheck disable=SC2329  # invoked indirectly: passed by name to run_row
row_async_grep() { # REQ-ARCH-006: the automatable half of G2 row 4 (inspection stays MANUAL)
  local bad=0
  if [[ -d src/telemetry ]]; then
    if grep -rn "std::process::Command" src/telemetry; then
      echo "^ std::process::Command under src/telemetry (REQ-ARCH-006/AC1)"; bad=1
    fi
  else
    echo "src/telemetry does not exist yet (T2.4)"
  fi
  # REQ-ARCH-006/AC2: `sh -c` whose command is not a single string literal.
  python3 - <<'PY' || bad=1
import pathlib, re, sys
shell = re.compile(r'Command::new\(\s*"(?:/bin/|/usr/bin/)?(?:ba|da)?sh"\s*\)')
bad = []
for f in sorted(pathlib.Path("src").rglob("*.rs")):
    text = f.read_text(encoding="utf-8")
    for m in shell.finditer(text):
        stmt = text[m.end():text.find(";", m.end())]
        c = re.search(r'"-c"', stmt)
        if not c:
            continue
        rest = stmt[c.end():]
        literal = re.match(r'\s*[\],]?\s*\)?\s*(?:\.arg\(\s*)?"[^"]*"\s*[)\]]', rest, re.S)
        if not literal:
            line = text.count("\n", 0, m.start()) + 1
            bad.append(f"{f}:{line}: sh -c with a non-literal command")
print("\n".join(bad) or "no sh -c with a formatted or variable command under src/")
sys.exit(1 if bad else 0)
PY
  return "$bad"
}

gate_g2() {
  local g1=v0.2.0   # G1 PASSED (evidence/G1.md, tag v0.2.0)
  add_row 1 "CI green" MANUAL "CI run on vnext HEAD: all jobs pass"
  run_row 2 "Structural checks: main.rs ≤ 150 lines; too_many_lines = 100, denied and enforced on lib + bins" \
    cargo test --test acceptance --locked g2_structure
  run_row 3 "Behavior preserved vs $g1 (tests, normalized bodies, attributes, cfg, snapshots)" \
    python3 "$TOOLS/preserve_tests.py" "$g1" HEAD
  run_row 3a "Behavior-diff self-test (the diff can fail)" \
    python3 -m unittest "$TOOLS/test_preserve_tests.py"
  run_row 4a "Async discipline grep: no std::process::Command in src/telemetry; no sh -c with a formatted command" \
    row_async_grep
  add_row 4 "Async discipline" MANUAL "inspect async paths for blocking calls/waits (REQ-ARCH-006/AC1)"
  run_row 5 "Traceability" python3 "$TOOLS/spec_lint.py" --tests --phase P2
  add_row D1 "Smoke" MANUAL "TUI with the fake runtime: hot-swap, tuner apply (temp router_ini), interrogator stream; behaves as at G1"
  add_row V "Independent verification and falsification" MANUAL "verifier ≠ implementer; rubric clean; re-run the G1 falsification set: every claim NOT_FALSIFIED"
  PROTECTED_SINCE=$g1
}

gate_g3() {
  add_row 1 "CI green" MANUAL "CI run on vnext HEAD: all jobs pass"
  run_row 2 "Acceptance suite (G3 tests from T3.0, unmodified)" cargo test --test acceptance --locked g3_
  add_row 3 "UDS security" MANUAL "T3.3 tests pass (REQ-SEC-008): cargo test --locked uds"
  run_row 4 "Traceability" python3 "$TOOLS/spec_lint.py" --tests --phase P3
  add_row D1 "Real host [HW]" MANUAL "user unit with a real llama-server: start; TUI attach/detach; lazyllama status over SSH"
  add_row V "Independent verification and falsification" MANUAL "verifier ≠ implementer; rubric clean; claims NOT_FALSIFIED: closing the TUI never stops inference; the daemon runs headless under systemd; the CLI works over SSH"
  PROTECTED_SINCE=v0.2.0
}

gate_g4() {
  add_row 1 "CI green" MANUAL "CI run on vnext HEAD: all jobs pass"
  run_row 2 "Acceptance suite (G4 tests from T4.0, unmodified)" cargo test --test acceptance --locked g4_
  add_row 3 "Hermetic env and router hardening" MANUAL "T4.4 and T4.5 tests pass (REQ-RT-021, REQ-RT-022): cargo test --locked runtime::"
  run_row 4 "No coupling" scripts/check-invariants.sh
  run_row 5 "Traceability" python3 "$TOOLS/spec_lint.py" --tests --phase P4
  add_row D1 "Upstream <-> Codacus without source changes [HW]" MANUAL "reference host: lazyllama runtime use upstream -> request -> lazyllama runtime use codacus-stable -> request; both serve; status shows the right SHA"
  add_row D2 "Tuner applies for real [HW]" MANUAL "change ctx_size in F4 and apply; check /props or logs: the value is in effect"
  add_row V "Independent verification and falsification" MANUAL "verifier != implementer; rubric clean; claims NOT_FALSIFIED: runtimes switch without editing source; unsupported settings never reach the runtime; the tuner's controls really apply; a chat model swap never stops a helper"
  PROTECTED_SINCE=v0.3.0
}

case "${1:-}" in
  counts) suite_counts; exit $? ;;
  G0) gate_g0 ;;
  G1) gate_g1 ;;
  G2) gate_g2 ;;
  G3) gate_g3 ;;
  G4) gate_g4 ;;
  *) echo "usage: scripts/gate.sh G0 | G1 | G2 | G3 | G4 | counts   (no rows defined for '${1:-}')" >&2; exit 2 ;;
esac

echo "## Gate $1 — automated rows at $(git rev-parse --short HEAD)"
echo
echo "| # | Check | Result | Command / procedure |"
echo "|---|---|---|---|"
printf '%s\n' "${ROWS[@]}"
for log in "$LOGDIR"/*.log; do
  id=$(basename "$log" .log)
  if printf '%s\n' "${ROWS[@]}" | grep -q "^| $id | .* | FAIL |"; then
    echo; echo "### Row $id output (last 40 lines)"; echo '~~~'; tail -n 40 "$log"; echo '~~~'
  fi
done
echo; echo "### Protected-path changes since $PROTECTED_SINCE (operator approves in evidence)"
protected_changes "$PROTECTED_SINCE"
exit $FAILED
