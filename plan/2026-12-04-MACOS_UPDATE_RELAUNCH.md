# Fix macOS relaunch after updating

- [x] Upgrade the workspace Tauri dependency to the release with the LaunchServices restart fix and review the resolved dependency changes.
- [x] Exercise relaunch from an isolated macOS LaunchAgent and run the required local Rust checks.
- [x] Review the plan against the implementation and verify both idle and manual updater paths use the corrected restart.
- [x] Review test coverage for the LaunchAgent regression and add targeted coverage if needed.
- [x] Reread the implementation for failed handoffs, duplicate instances and normal exit behavior.
- [x] Sign, commit and push the validated changes.
- [ ] Validate the source in hosted CI.
- [ ] Release v0.0.198, monitor the release and downstream delivery, and verify published artifacts.

Tauri 2.11.3 spawns the updated binary as a child of the old login-agent process. When the job exits, its replacement can be terminated before startup. Tauri 2.12.2 uses LaunchServices to launch the app in a separate job. Test with disposable macOS fixtures and leave the running installation available.

## Implementation and relaunch test

The workspace requires Tauri 2.12.2 or later and resolves to 2.12.7.
The updater, autostart, and process plugins keep their existing versions.
The idle timer calls `AppHandle::restart`, and the manual update uses the
process plugin's `request_restart`. Both reach the same Tauri restart code.
The regenerated capability schemas describe the new core commands without
granting any new permissions.

A disposable macOS LaunchAgent started an ad-hoc-signed fixture bundle. The
test replaced the bundle on disk and asked the original process to call
`tauri::process::restart`. On 2.11.3 the agent exited and no replacement
survived. On 2.12.7 the updated bundle ran as a child of launchd in a separate
process group and stayed alive after the agent exited.

A separate desktop smoke test built LocalRouter with an isolated bundle
identifier, config directory, file keychain, and loopback ports. The test
started it through a LaunchAgent, swapped in the replacement bundle, invoked
the desktop process plugin's restart command, and verified that the new
process answered `/health`. The installed instance was outside both tests.

## Local validation

- Rust stable 1.100.1 passed formatting and workspace Clippy for all targets.
- Workspace tests recorded 6,063 passes and one timing failure. The MCP
  session-expiration test passed on a serial rerun of all nine tests in its
  target.
- The desktop frontend built and all 161 frontend unit tests passed.
- A dry run of the release workflow's version bump preserved Tauri 2.12.7
  in the lockfile.
