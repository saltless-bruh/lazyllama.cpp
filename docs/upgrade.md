# Upgrading

## The tuner no longer edits router.ini (v0.4)

The tuner now changes profiles, not the router preset. Nothing writes your `router.ini`.

- With a v1 config the tuner is read-only. Run `lazyllama config migrate` (managed mode).
- In external mode the tuner is read-only: edit the arguments of your systemd unit or your
  `router.ini` yourself.
- The fields `defrag-thold`, `metrics` and the API Key toggle are gone. Put a flag that has no
  control in the profile's `extra_args`. The hot-swap's warm-up call now always sends
  `infer_bearer` to a loopback router.

## Saltnitor → LazyLlama (after v0.3.0)

The project is now **LazyLlama** (GitHub repo `lazyllama.cpp`, command `lazyllama`; CR-15).
Every name the program owns changed:

| Before | After |
|---|---|
| `saltnitor` command | `lazyllama` |
| `~/.config/saltnitor/config.toml` | `~/.config/lazyllama/config.toml` |
| `$XDG_RUNTIME_DIR/saltnitor/` (socket, token, lock) | `$XDG_RUNTIME_DIR/lazyllama/` |
| `~/.local/state/saltnitor/history` | `~/.local/state/lazyllama/history` |
| `saltnitor.service`, `saltnitor-system.service` | `lazyllama.service`, `lazyllama-system.service` |
| `SALTNITOR_*` env var names in the examples | `LAZYLLAMA_*` |
| `RUST_LOG=saltnitor=…` | `RUST_LOG=lazyllama=…` |
| `/v1/models` `"owned_by": "saltnitor"` | `"owned_by": "lazyllama"` |

**What keeps working until v1.0 (REQ-MIG-008).** If `~/.config/lazyllama/config.toml` does not
exist, the old `~/.config/saltnitor/config.toml` is loaded, read only, with a warning. A secret
named `LAZYLLAMA_*` in your config that is unset falls back to the matching `SALTNITOR_*` variable,
with a warning. The TUI reads the old console history if the new one is missing; it saves to the
new path. Model and profile names do not change.

**Steps:**

1. Stop and disable the old unit: `systemctl --user disable --now saltnitor`.
2. Install the new command: `cargo install --locked --path .` (gives `~/.cargo/bin/lazyllama`);
   then remove the old one: `cargo uninstall saltnitor`.
3. Install the new unit: `cp examples/systemd/lazyllama.service ~/.config/systemd/user/`,
   `systemctl --user daemon-reload`, `systemctl --user enable --now lazyllama`.
   Remove `~/.config/systemd/user/saltnitor.service`.
4. Optional: `mv ~/.config/saltnitor ~/.config/lazyllama` to stop the warning. If your config
   names `SALTNITOR_*` variables, rename them in the config and in your environment.
5. Rename the GitHub repository to `lazyllama.cpp`; GitHub redirects the old URL. Update your
   clone with `git remote set-url origin https://github.com/saltless-bruh/lazyllama.cpp.git` (or the `git@github.com:` form if you push over SSH).
6. Clients (OpenCode etc.) need no change: the port, routes and model names are the same.
