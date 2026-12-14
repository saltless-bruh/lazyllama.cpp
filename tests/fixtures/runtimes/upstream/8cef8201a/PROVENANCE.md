# Upstream runtime capture — llama.cpp 8cef8201a

- `help.txt`, `version.txt`: captured by the operator on the reference host on 2026-12-12 from
  `~/ai-models/llama.cpp/build/bin/llama-server --help` / `--version` (build 9105, 8cef8201a).
- `models.json`: copied from `tests/fixtures/captures/g2/r0/models.json` (router `/models` captured
  during G2 while the upstream `llama-router` service served port 8080). The live router on
  2026-12-12 runs the Codacus build, so no fresh upstream `/models` sample was taken; the Codacus
  sample belongs to T4.13.
