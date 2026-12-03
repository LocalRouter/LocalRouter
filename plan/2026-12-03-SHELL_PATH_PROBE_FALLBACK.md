# Shell PATH probe: survive a slow login shell

- [x] Reproduce: stdio MCP servers fail with `Failed to spawn MCP process 'npx'` after login.
- [x] Fix `lr_utils::binary::shell_env()` (timeout, fallback cache, fallback PATH).
- [x] Start the probe at launch; keep MCP callers off runtime worker threads.
- [x] Tests for the fallback PATH and cache expiry.
- [x] Plan review, test coverage review, bug hunt.
- [x] Local validation, commit and push.

## Problem

macOS starts LocalRouter at login through `~/Library/LaunchAgents/LocalRouter.plist`, with
`PATH=/usr/bin:/bin:/usr/sbin:/sbin`. Stdio MCP servers get the user's PATH from
`shell_env()`, which asks `$SHELL -lic 'echo $PATH'`. A real zsh profile (nvm, sdkman, asdf)
measured 6.6s on a cold start and ~1.5s warm, against a 5s timeout. On timeout `shell_env()`
fell back to the process PATH and cached that **for the life of the process**, so every
stdio server launched with the bare PATH:

- `npx -y @bitwarden/mcp-server`, `netget --mcp`: `Failed to spawn MCP process 'npx': No such
  file or directory (os error 2)`.
- `/opt/homebrew/bin/npx …`: npx starts, its `#!/usr/bin/env node` cannot find `node`, it exits,
  and the first write fails with `Failed to write to stdin: Broken pipe (os error 32)`.

Launching from a terminal (inherited PATH) or restarting later (warm shell) hid the bug.

## Change

`crates/lr-utils/src/binary.rs`:

- `SHELL_PATH_TIMEOUT` 5s → 20s.
- The cache records whether its PATH is authoritative (login shell on Unix, registry on
  Windows). A fallback is reused for 30s (`FALLBACK_RETRY_AFTER`) and then probed again.
- Rebuilds are serialized (`REBUILD` mutex, re-checked after acquiring), so servers starting
  together share one probe.
- The fallback PATH is the process PATH followed by the existing `fallback_bin_dirs()` that
  exist (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/bin`, …); skipped under
  Flatpak, where the PATH describes the host.
- `warm_shell_env()` starts the probe on a background thread; `main.rs` calls it before GUI
  startup.

`crates/lr-mcp`: `manager::shell_env_async()` runs the probe on the blocking pool; the two stdio
start paths and custom-server discovery use it.

## Tests

`fallback_path_appends_missing_dirs_after_process_path`,
`fallback_path_without_process_path_uses_extra_dirs`,
`fallback_env_expires_but_authoritative_env_does_not`; existing `binary` tests unchanged.
