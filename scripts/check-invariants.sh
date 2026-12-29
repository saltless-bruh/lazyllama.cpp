#!/usr/bin/env bash
# Invariant scan (REQ-CI-008/AC1): fails on new violations; pre-existing ones live in the ratchet
# file scripts/invariants-baseline.txt (rule<TAB>file:line), which may only shrink (AC3).
# Each failure prints the rule, the location, and how to fix it (AC2).
# Exempt one line with: invariants: allow <rule> — <reason>
set -uo pipefail
ROOT="$(git rev-parse --show-toplevel)"; cd "$ROOT" || exit 1
BASELINE=scripts/invariants-baseline.txt
declare -A FIX=(
  [kill-by-name]="signal an exact PID through src/process.rs (INV-09); never killall/pkill"
  [home-path]="read the path from config (router_ini, XDG dirs) or an env var; never a user's home (INV-16)"
  [secret]="load the key from <key>_env / <key>_file (REQ-SEC-003); never a literal"
  [build-tool]="runtime channels are built by the operator; src/ never runs git/cmake/make (INV-12)"
  [tui-boundary]="return an Action from the mode's keys.rs and do the work in src/tui/dispatch.rs (design §4)"
  [file-size]="split the file by responsibility; 400 lines before #[cfg(test)] is the cap (design §5)"
  [vague-name]="name the file for what it does (design §2 anti-goals)"
  [artifact]="untrack it (git rm --cached) and add it to .gitignore (REQ-REPO-002)"
  [old-name]="the project is LazyLlama (CR-15): use lazyllama / LAZYLLAMA; old-name lookups live only in src/config/legacy.rs (REQ-MIG-008)"
  [fork-literal]="name a fork only in src/runtime/codacus.rs or the parameter registry data (src/model/params.rs, param_table.rs); use neutral text here (INV-11)"
)
hits=()   # "rule<TAB>file:line<TAB>message"
scan() { # rule, grep -E pattern, pathspec...   (SCAN_FLAGS=-i: any case)
  local rule=$1 pat=$2; shift 2
  while IFS= read -r line; do
    [[ $line == *"invariants: allow $rule"* ]] && { echo "marker: $line"; continue; }
    hits+=("$rule"$'\t'"${line%%:*}:$(cut -d: -f2 <<<"$line")"$'\t'"$(cut -d: -f3- <<<"$line")")
  done < <(git grep -nE ${SCAN_FLAGS:+"$SCAN_FLAGS"} "$pat" -- "$@" 2>/dev/null || true)
}
scan kill-by-name '\b(killall|pkill)\b' 'src/' 'tools/*/src/'
scan home-path    '/home/[a-z_][a-z0-9_-]*/' ':!docs/specs' ':!*.md' ':!tests/fixtures/captures'
# tests/ is out of scope: the protected acceptance suite carries placeholder bearer tokens.
scan secret       '(sk-[A-Za-z0-9]{8,}|Bearer [A-Za-z0-9._-]{12,}|api[_-]?key *= *"[^"$<]{8,}")' 'src/' 'scripts/' 'examples/' '.github/' 'tools/*/src/' 'README.md'
scan build-tool   'Command::new\("(git|cmake|make)"\)' 'src/'
# old-name (T4.20, CR-15): history keeps the old name (spec changelog, CRs, evidence, past plans and
# briefs, released CHANGELOG entries, fixtures, baseline literals); everything else is renamed.
scan old-name     '[Ss]altnitor|SALTNITOR' ':!src/config/legacy.rs' ':!docs/specs/vnext/' \
  ':!docs/superpowers/plans/' ':!docs/superpowers/briefs/g[123]-*' ':!docs/superpowers/specs/2026-0*' \
  ':!docs/superpowers/specs/2026-1[01]-*' ':!docs/superpowers/specs/2026-12-03-*' ':!CHANGELOG.md' \
  ':!tests/fixtures/' ':!.gitignore' ':!scripts/check-invariants.sh' ':!scripts/gate.sh' ':!CLAUDE.md' \
  ':!docs/upgrade.md' ':!README.md'
# fork-literal (REQ-CI-008/AC4, INV-11): a fork is named, in a line or a file name, only in its
# backend module and in the parameter registry data.
fork_names='qwen|codacus'
fork_scope=('src/' ':!src/runtime/codacus.rs' ':!src/model/params.rs' ':!src/model/param_table.rs')
SCAN_FLAGS=-i scan fork-literal "$fork_names" "${fork_scope[@]}"
while IFS= read -r f; do
  hits+=("fork-literal"$'\t'"$f:1"$'\t'"fork name in a file name")
done < <(git ls-files -- "${fork_scope[@]}" | grep -iE "$fork_names")
# tui-boundary (design §5): only src/tui/dispatch.rs may do I/O or call side-effect functions.
# Importing types (process::ProcessInfo, process::Target) stays allowed; only the calls below are banned.
tui_banned_calls=(
  'process::(terminate|terminate_guarded|kill|kill_guarded|runtime_tree)\('
  'service::[a-z_:]+::(run|run_and_report|apply|spawn_[a-z_]+)\('
  'model::(hotswap|interrogate)::[a-z_]+\('
  '\.ensure\('
)
tui_banned_io='reqwest::|std::process::Command|tokio::process|rustix::process::kill|pidfd_send_signal|nix::sys::signal'
tui_pat="$tui_banned_io"; for c in "${tui_banned_calls[@]}"; do tui_pat+="|$c"; done
scan tui-boundary "$tui_pat" 'src/tui/' ':!src/tui/dispatch.rs'
# vague-name (design §5): a file or directory under src/ named for nothing in particular.
banned_names='utils util helpers helper common misc manager stuff shared'
while IFS= read -r f; do
  IFS=/ read -ra parts <<<"${f%.rs}"
  for part in "${parts[@]}"; do
    for b in $banned_names; do
      [[ $part == "$b" ]] && { hits+=("vague-name"$'\t'"$f:1"$'\t'"vague name '$b'"); break 2; }
    done
  done
done < <(git ls-files -- ':(glob)src/**/*.rs')
# file-size (design §5): lines before the first column-0 #[cfg(test)]; tests.rs is exempt. Keyed at line 1.
while IFS= read -r f; do
  [[ ${f##*/} == tests.rs ]] && continue
  n=$(awk '/^#\[cfg\(test\)\]/{print NR-1; f=1; exit} END{if(!f)print NR}' "$f")
  (( n > 400 )) && hits+=("file-size"$'\t'"$f:1"$'\t'"$n lines before the test module (cap 400)")
done < <(git ls-files -- ':(glob)src/**/*.rs')
# `:(glob)**/` makes each pattern match at any depth, not only at the repository root (REQ-REPO-002/AC1).
for f in $(git ls-files -- ':(glob)**/router.ini' '*.gguf' ':(glob)**/target/**' \
    ':(glob)**/lazyllama_crash_*' ':(glob)**/.lazyllama_history' ':(glob)**/saltnitor_crash_*' ':(glob)**/.saltnitor_history' ':(glob)**/crash_dump_*' \
    ':(glob)**/*.trace.csv' ':(glob)**/benchmark-results/**' ':(glob)**/*.local.toml' \
    ':(glob)**/.vscode/**'); do
  hits+=("artifact"$'\t'"$f:1"$'\t'"tracked runtime artifact")
done
# ratchet
declare -A base=(); while IFS=$'\t' read -r r loc; do [[ -n $r && $r != \#* ]] && base["$r"$'\t'"$loc"]=1; done < "$BASELINE"
declare -A seen=()
status=0
for h in "${hits[@]}"; do
  IFS=$'\t' read -r rule loc msg <<<"$h"; key="$rule"$'\t'"$loc"; seen["$key"]=1
  [[ -n ${base[$key]:-} ]] && continue
  printf 'RULE %s %s: %s\n  fix: %s\n' "$rule" "$loc" "$msg" "${FIX[$rule]}"; status=1
done
for key in "${!base[@]}"; do
  if [[ -z ${seen[$key]:-} ]]; then
    IFS=$'\t' read -r rule loc <<<"$key"
    printf 'RULE ratchet %s: baseline entry no longer occurs (%s)\n  fix: delete the line from %s — the ratchet only shrinks (REQ-CI-008/AC3)\n' "$loc" "$rule" "$BASELINE"; status=1
  fi
done
[[ $status -eq 0 ]] && echo "invariants: clean (${#base[@]} ratcheted)"
exit $status
