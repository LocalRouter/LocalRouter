# Background service, installed from the desktop app

**Date**: 2026-12-22. Builds on [2026-12-22-SERVER_UI_SPLIT.md](2026-12-22-SERVER_UI_SPLIT.md).

## Goal

One button in Settings > Servers moves the server of this computer out of the
app into a background service: the gateway keeps running when the app quits
and starts at login. Another button moves it back. Settings, clients, keys and
the gateway address stay the same.

## Decision: the service runs the app's own program

`localrouter --server` runs the core without a window, as `--mcp-bridge`
already runs without one. Compared with a second program (`localrouterd`) in
the bundle:

| | App's own program | `localrouterd` in the bundle |
|---|---|---|
| Size of the app | unchanged | larger by a whole server and a second copy of the UI |
| deb, rpm, AUR, Homebrew, Scoop, MSI, NSIS, DMG | unchanged | each must carry it, and macOS must sign it |
| macOS keychain | same signature, so items stay readable | one password prompt per key |
| Windows | already a program without a console | needs a hidden console |
| Version | always the app's | can drift |

`localrouterd` stays the program for machines without a desktop.

## Behaviour

- **Install**: check that this copy can be a service, hand over credentials
  (Linux), stop the built-in server, register and start the service, wait
  until it answers, then switch to it. Any failure removes the service and
  brings the built-in server back.
- **Remove**: stop and unregister the service, start and use the built-in
  server (also when the app controlled another server, so this computer keeps
  a gateway), forget the entry in the server list.
- **Switching to the built-in server** while the service is installed offers
  to remove the service: both use the same folder and port.
- **App update**: the service runs the old version until the app restarts it,
  when no request is in progress. The automatic update waits for idle time of
  the service as it does for the built-in server. On Windows the service is
  stopped before the installer runs, because it locks the program.
- **At start the app repairs** a registration that no longer matches (moved
  app, new template), a service that does not run, and a built-in choice left
  behind while the service is installed.

| System | Mechanism | Restart after a crash | Stop |
|---|---|---|---|
| macOS | launchd agent `ai.localrouter.server` | yes | SIGTERM |
| Linux | systemd user unit `localrouter-server.service` | yes | SIGTERM |
| Windows | `HKCU\...\Run`, started detached | when the app starts | request file |

Windows uses the Run key and not the Task Scheduler because a logon task can
need administrator rights.

Names get a suffix for other environments (`-dev`, `LOCALROUTER_ENV`).

Not offered, with the reason shown: Flatpak, Snap, Docker, Nix (the program
has no stable path or cannot register host services), Linux without systemd,
and on macOS an app that runs from the disk image or a translocated path.

**Linux credentials.** Release builds keep them in the kernel keyring, which a
service cannot rely on. Installing copies the server's entries (listed by
`/proc/keys`) to `secrets.json` and leaves the marker `secrets-in-file` next to
it. With the marker the app uses the file too, falls back to the keyring for
what is missing there, and no longer moves the file into the keyring when the
configuration loads. A `secrets.json` without the marker, left by an earlier
version, is treated as before.

**Log**: `logs/server.log` in the configuration folder, rotated at 5 MB.

## Steps

0. Save this plan; track the steps in the todo list.
1. `crates/lr-service`: definitions, install/start/stop/remove per system, log
   file, stop request. No Tauri. Checked for Windows with `cargo check --target`.
2. `lr-core`: `run_until_stopped` shared with `localrouterd`; command
   `get_gateway_activity`; public core lock name.
3. `lr-api-keys`: move keyring entries to the file on Linux.
4. Desktop: `--server`; `backend/service.rs` (install, remove, restart,
   status, repair); updater asks the service for activity; host commands.
5. Frontend: card and dialogs in Settings > Servers, switch guard, update
   helper, types, demo mock, browser bridge.
6. Docs: REMOTE_SERVER.md, packaging READMEs, AGENTS.md, Homebrew `zap`.

## Final steps

1. **Plan review**: compare with the implementation.
2. **Test coverage review**: unit tests for definitions, paths, log rotation,
   key listing, switch guard; e2e for the card; a real run on macOS with an
   isolated home and its own label.
3. **Bug hunt**: re-read with fresh eyes: races, rollback, leftovers.
4. **Commit and push**: merge with `--no-ff`, push, watch the website deploy.
