#!/usr/bin/env bash
# Build the Codacus llama.cpp fork into the testing channel (REQ-RT-011).
#
# The operator runs this by hand. LazyLlama never runs git, cmake or make, and never writes into
# a runtime directory. The script writes only ~/ai-runtimes/codacus-testing: the stable channel
# gets a new build only through `lazyllama runtime validate` and `lazyllama runtime promote`.
#
# Usage: build-codacus.sh [extra cmake options]
# Optional env: CODACUS_REPO, CODACUS_BRANCH.
set -euo pipefail

repo="${CODACUS_REPO:-https://github.com/thecodacus/llama.cpp}"
branch="${CODACUS_BRANCH:-perf}"
runtimes="${HOME:?HOME is not set}/ai-runtimes"
dest="${runtimes}/codacus-testing"

# A link from the testing channel to the stable one would rebuild the build in use.
if [[ -e "${dest}" && -e "${runtimes}/codacus-stable" && "${dest}" -ef "${runtimes}/codacus-stable" ]]; then
  echo "error: ${dest} is the stable channel; not building" >&2
  exit 1
fi

mkdir -p "${runtimes}"
if [[ -d "${dest}/.git" ]]; then
  git -C "${dest}" fetch origin "${branch}"
  git -C "${dest}" checkout --detach FETCH_HEAD
else
  git clone --branch "${branch}" "${repo}" "${dest}"
fi

cmake -S "${dest}" -B "${dest}/build" -DCMAKE_BUILD_TYPE=Release -DGGML_CUDA=ON "$@"
cmake --build "${dest}/build" --config Release --parallel "$(nproc)" \
  --target llama-server llama-bench llama-moe-trace

printf '\nBuilt %s\n' "$(git -C "${dest}" rev-parse HEAD)"
printf 'Next: lazyllama runtime validate <id of the testing runtime>\n'
