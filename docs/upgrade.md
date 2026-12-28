# Upgrading

## Config v1 to v2 (unreleased, after 0.3.0)

A v1 config (no `schema_version`, or `1`) still loads. It is converted in memory with the same
mapping as `config migrate`, nothing is written, and the daemon logs a deprecation note. Its
`router_ini` is read for its sections (they become profiles) and is still handed to the router
unchanged. Every v2 key is in [configuration](configuration.md).

```
v1 config.toml + router.ini ──config migrate──▶ v2 config.toml ──daemon──▶ preset in the state dir
        │                                       (profiles)
        └──▶ config.toml.v1.bak + a copy of the INI
```

**Steps** (the mapping and the refusals are in [cli](cli.md#config-migrate)):

1. Run `lazyllama config migrate`. Add `--router-ini <path>` to name another INI.
2. Read the notes that it prints. They name the v1 keys that v2 has no place for, and each
   sampler key of the INI (`temp`, `top-p`, ...). A router preset ignores a sampler key, so the
   migration drops it. Set that value in each request.
3. Run `lazyllama config check`.
4. Restart the daemon.

The migrated file says `security.require_auth = false`, because v1 never required a key. A new v2
file defaults to `true`. To require keys, add `[[security.keys]]` and set it to `true`.

`config migrate` refuses a v1 file with profiles or router sections but no `llama_server`. In
external mode, set `llama_server` **and** `runtime_process_mode = "external"`. With
`llama_server` alone the daemon changes to managed mode and starts its own `llama-server`. Or
stay on v1. `config migrate` also refuses a literal `control_token` (use `control_token_env` or
`control_token_file`) and a literal `infer_bearer`.

After the migration, in managed mode your `router.ini` is no longer used or changed: an edit to
it has no effect. Edit the profiles. To roll back, restore `config.toml.v1.bak` as
`config.toml` and restart the daemon.

**A v1 file with `infer_bearer`** (the key of your router):

1. Remove the `infer_bearer` line.
2. Run `lazyllama config migrate`.
3. In external mode, add `api_key_env = "<variable>"` or `api_key_file = "<path>"` under
   `[upstream]` in the new file. Give the daemon that variable, or make the file mode 0600.
4. Restart the daemon.

In managed mode, skip step 3: the daemon makes its own key.

## The tuner no longer edits router.ini (unreleased, after 0.3.0)

The tuner now changes profiles, not the router preset. Nothing writes your `router.ini` (the
baseline defect BD-06, a hard-coded INI path that was rewritten in place, is gone).

- With a v1 config the tuner is read-only. Run `lazyllama config migrate`.
- With your own `router_ini` in the config the tuner is read-only.
- In external mode the tuner is read-only: edit the arguments of your systemd unit or your
  `router.ini` yourself.
- The fields `defrag-thold`, `metrics` and the API Key toggle are gone. Put a flag that has no
  control in the profile's `extra_args`. The hot-swap's warm-up call now always sends the v1
  `infer_bearer`, when there is one, to a loopback router.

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
