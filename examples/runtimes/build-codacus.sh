#!/usr/bin/env bash
# Build the Codacus llama.cpp fork for the testing channel (REQ-RT-011).
#
# The operator runs this by hand. LazyLlama never runs git, cmake or make, and never writes into
# a runtime directory. The script writes only under ~/ai-runtimes/codacus-testing.
#
# Each commit has its own source tree, src-<commit> (a git worktree), and its own build
# directory, build-<commit>, which is never built again once it is complete. The shared checkout
# stays on the commit it was cloned at, so each tree names the commit of its build. `runtime promote` copies paths, so a runtime (and its `previous`) keeps using
# the directory it was validated in: do not delete or rebuild a build that the config names.
# Old builds stay; disk use grows with each commit.
#
# Usage: build-codacus.sh [extra cmake options]
# Optional env: CODACUS_REPO, CODACUS_BRANCH.
set -euo pipefail

repo="${CODACUS_REPO:-https://github.com/thecodacus/llama.cpp}"
branch="${CODACUS_BRANCH:-perf}"
runtimes="${HOME:?HOME is not set}/ai-runtimes"
dest="${runtimes}/codacus-testing"

# A link from the testing channel to the stable one would change the sources of the stable one.
if [[ -e "${dest}" && -e "${runtimes}/codacus-stable" && "${dest}" -ef "${runtimes}/codacus-stable" ]]; then
  echo "error: ${dest} is the stable channel; not building" >&2
  exit 1
fi

mkdir -p "${runtimes}"
if [[ ! -d "${dest}/.git" ]]; then
  git clone --branch "${branch}" "${repo}" "${dest}"
fi
git -C "${dest}" fetch origin "${branch}"
commit="$(git -C "${dest}" rev-parse --short=12 FETCH_HEAD)"
src="${dest}/src-${commit}"
build="${dest}/build-${commit}"
marker="${build}/.lazyllama-build-complete"

if [[ -e "${marker}" ]]; then
  echo "error: ${commit} is already built in ${build}; nothing changed" >&2
  exit 1
fi

# a tree that is there is from a build that did not finish: it is at this commit already
if [[ ! -e "${src}/.git" ]]; then
  git -C "${dest}" worktree add --detach "${src}" FETCH_HEAD
fi
cmake -S "${src}" -B "${build}" -DCMAKE_BUILD_TYPE=Release -DGGML_CUDA=ON "$@"
cmake --build "${build}" --config Release --parallel "$(nproc)" \
  --target llama-server llama-bench llama-moe-trace

# the last step: a directory without it is continued, not trusted
: >"${marker}"

cat <<EOT

Built ${commit}. Put these lines in the testing runtime of your config:

server = "${build}/bin/llama-server"
bench = "${build}/bin/llama-bench"
moe_trace = "${build}/bin/llama-moe-trace"
root = "${src}"

Then:
  lazyllama config reload
  lazyllama runtime validate <testing runtime id>
  lazyllama runtime promote <testing runtime id> --to <stable runtime id>
EOT
