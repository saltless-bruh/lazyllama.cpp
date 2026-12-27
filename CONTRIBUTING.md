# Contributing to LazyLlama

First off, thank you for considering contributing to LazyLlama!

LazyLlama is built in Rust using the `ratatui` library. Our goal is to maintain a high-performance, visually dense, and hardware-agnostic terminal dashboard.

## Where things live

LazyLlama is one process. Everything that changes what the screen shows arrives as an `Event` on one
`tokio::mpsc` channel (`src/events.rs`). The screen never reads the outside world directly.

```
src/
 ├ main.rs            parse the command line, call cli::run, exit with its code
 ├ startup.rs         daemon start-up pieces: settings, preflight, host probe, control API
 ├ lib.rs             the library surface tests import
 ├ events.rs          enum Event: producers → daemon hub, and daemon bridge → TUI
 ├ error.rs           API error envelope and code catalog
 ├ cli/               {args, output, session, status, catalog, control, config_check}.rs  exit codes, --json
 ├ client/            {transport, events}.rs  socket → loopback client used by the TUI and the CLI
 ├ daemon/            {state, server, tasks, wire, admin, actions, events, paths, token, lock, shutdown}.rs
 ├ runtime/           {mod, backend, llama_cpp, instances, env, launch, resolved, lifecycle, load, monitor, guard, process, health, logs, capability, capability_help, capability_probe, fingerprint, fingerprint_git, preset, preset_listing, router, plan, reconcile, facts, resident, switch, switch_target, reload_model}.rs
 │                    Backend trait, main instance + resident unit, hermetic env, llama-server under runtime-guard
 ├ config/            {mod, schema, loader, validation}.rs
 ├ proxy/             {mod, routes, auth, ensure, envelope, streaming, body_guard, inflight, openai, health}.rs  control API :8765
 ├ model/             oracle.rs, hotswap.rs, interrogate.rs, discovery.rs
 ├ telemetry/         {system, gpu, nvidia_smi, hw_poller, port_audit, error}.rs
 ├ service/           {systemd, journal, preflight, error}.rs
 ├ process/           {table, identity, target, signal, runtime_tree, error}.rs
 └ tui/
    ├ run.rs          run_client (the `tui` command), terminal setup, the event pump
    ├ bridge.rs       daemon events → Event; reconnects; the only producer besides keys
    ├ offline.rs      the OFFLINE screen; screens.rs: F6 Processes, F7 Logs; modes/{runtime,models,tuner}: F2-F4
    ├ events.rs       fold an Event into App
    ├ input.rs        key poller
    ├ keys.rs         route_key: picks the active mode, fixed precedence
    ├ action.rs       enum Action: everything a screen can ask for
    ├ dispatch.rs     match Action → one admin API call (the only tui file with side effects)
    ├ state/          App and shared state
    ├ widgets/        drawing pieces used by more than one screen
    └ modes/          one folder per screen, each with {mod, keys, panel}.rs
        dashboard  hotswap  tuner  runtime  models  inspectors  console  help  search   (search has no panel.rs)
```

Other top-level files under `src/` (`app.rs`, `auth.rs`, `config_v1.rs`, `control_api.rs`, `gpu.rs`,
`hotswap.rs`, `interrogate.rs`, `proc_keys.rs`, `proxy_stream.rs`, `systemctl.rs`, `ui.rs`) are shims,
see "The shim rule". `src/ui.rs` also holds the insta snapshot tests, because the module path names
the `.snap` files.

### One key press

```
 key ─▶ tui/input.rs ─▶ Event::Key ─▶ tui/run.rs ─▶ tui/keys.rs (route_key)
                                                        │ picks the active mode
                                                        ▼
                                      modes/hotswap/keys.rs ─▶ Some(Action::...)
                                                        │
                                      tui/dispatch.rs  ◀┘  match Action
                                                        │
                                  model/ · service/ · process/ do the work
                                                        │
                       Event back on the same mpsc channel ─▶ tui/events.rs ─▶ App ─▶ panel.rs redraws
```

A `keys.rs` only reads state and returns an `Action`. A `panel.rs` only draws. Side effects live in
`dispatch.rs` and the work modules. Key precedence is fixed: pending kill confirm, the F2-F4 and F7 screens, inspectors,
console (hot-swap deck, then input line), help, search, dashboard.

### CI guards

`scripts/check-invariants.sh` runs in CI. It has a ratchet file (`scripts/invariants-baseline.txt`) that
may only shrink. Three of its rules protect this layout.

| Rule | Fails when | How to fix |
|---|---|---|
| `tui-boundary` | A file under `src/tui/` other than `dispatch.rs` uses `reqwest`, spawns a process, sends a signal, or calls a side-effect function (`process::terminate`, `service::...::run`, `model::hotswap::...`, `.ensure(`) | Return an `Action` from the mode's `keys.rs` and do the work in `src/tui/dispatch.rs`. Importing types such as `process::ProcessInfo` is fine |
| `file-size` | A `src/**/*.rs` file has more than 400 lines before its first column-0 `#[cfg(test)]` | Split the file by responsibility. A file named `tests.rs` is exempt |
| `vague-name` | A file or directory under `src/` is named `utils`, `util`, `helpers`, `helper`, `common`, `misc`, `manager`, `stuff` or `shared` | Name it for what it does |

`fork-literal` (INV-11) fails when `qwen` or `codacus`, in any case, is in a line or a file name under
`src/`. Only `src/runtime/codacus.rs` and the registry data (`src/model/params.rs`,
`src/model/param_table.rs`) may name a fork. Use neutral text elsewhere. The one exempted line is the
module declaration in `src/runtime/mod.rs`, which needs the file name.

Two more limits come from clippy: no function over 100 lines (`clippy::too_many_lines`, threshold in
`clippy.toml`), and `src/main.rs` stays at or under 150 lines.

### The shim rule

When a module moves, tests and the acceptance suite still import the old path. The old file stays as a
shim: its first line is `//! Moved to crate::<new::path>; this re-export keeps existing imports working.`
and the rest is `pub use crate::<new::path>::*;` or a named list. Put no code in a shim. Write new code
at the new path. Remove a shim only in a phase that may edit the tests that import it.

### Standard Verification

Run these before every commit, one at a time (cargo holds a lock):

```bash
cargo build --locked
cargo test --all --locked
cargo fmt --all --check
cargo clippy --all-targets --all-features --locked -- -D warnings
python3 docs/specs/vnext/tools/spec_lint.py
scripts/check-invariants.sh
scripts/test-check-invariants.sh
python3 -m unittest discover -s docs/specs/vnext/tools      # spec_lint self-test
```

The project is spec-driven: read `CLAUDE.md` and `docs/specs/vnext/` before changing behavior. Do not
change an existing test's name, assertions or snapshot to make a change pass.

## 🛠️ Development Setup

1. Fork the repository and clone it locally.
    
2. Ensure you have Rust installed (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`).
    
3. Run `cargo run` to test locally. Note: GPU features require `nvidia-smi` to be present on your system.
    

## 🚀 Pull Request Process

1. Create a new branch (`git checkout -b feature/your-feature-name`).
    
2. Make your changes. Ensure the UI remains responsive and does not block the main Tokio thread.
    
3. Run `cargo fmt` and `cargo clippy` to ensure code style consistency.
    
4. Submit your PR!
