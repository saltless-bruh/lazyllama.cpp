# Codacus runtime capture: thecodacus/llama.cpp `perf` 27c54b4bb

Captured by the operator on the reference host on 2026-12-26 from
`~/ai-runtimes/codacus-stable/build/bin/` (0.3.0-dev, build 10818, commit 27c54b4bb).

- `<tool>.help.txt`, `<tool>.version.txt`: stdout and stderr of `<tool> --help` and
  `<tool> --version` for `llama-server`, `llama-bench` and `llama-moe-trace`.
- `llama-bench` has no `--version`: its version file holds the error and the usage text.
- `llama-moe-trace` was not in the first build. It was built from the same commit after the
  other captures. That build also compiled the shared libraries again.
- `models.json`: `GET /models` of the router that LazyLlama ran from this build in managed mode.
  It names the key file, never the key.
- The home directory is replaced by `<HOME>`. Nothing else was edited.
