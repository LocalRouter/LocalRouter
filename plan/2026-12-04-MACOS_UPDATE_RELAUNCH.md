# Fix macOS relaunch after updating

- [x] Upgrade the workspace Tauri dependency to the release with the LaunchServices restart fix and review the resolved dependency changes.
- [x] Exercise relaunch from an isolated macOS LaunchAgent and run the required local Rust checks.
- [x] Review the plan against the implementation and verify both idle and manual updater paths use the corrected restart.
- [x] Review test coverage for the LaunchAgent regression and add targeted coverage if needed.
- [x] Reread the implementation for failed handoffs, duplicate instances and normal exit behavior.
- [x] Sign, commit and push the validated changes.
- [x] Validate the initial source in hosted CI.
- [x] Dispatch v0.0.198 and diagnose the packaging failure.
- [x] Align the JavaScript and Rust Tauri versions and build a local macOS app bundle through the Tauri CLI.
- [x] Verify release notes compare against the latest published version.
- [x] Review, validate, sign and push the packaging fix.
- [x] Release v0.0.199, monitor downstream delivery and verify the published artifacts.

Tauri 2.11.3 spawns the updated binary as a child of the old login-agent process. When the job exits, its replacement can be terminated before startup. Tauri 2.12.2 uses LaunchServices to launch the app in a separate job. Test with disposable macOS fixtures and leave the running installation available.

## Implementation and relaunch test

The workspace requires Tauri 2.12.2 or later within the 2.12 series and resolves to 2.12.7.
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

## Packaging recovery

[v0.0.198](https://github.com/LocalRouter/LocalRouter/actions/runs/47396306370)
created its tag, then the Tauri CLI rejected the 2.11 JavaScript API alongside
the 2.12 Rust crate. Use v0.0.199 for the corrected build and compare its
release notes against the published v0.0.197 release.

An additional isolated desktop test completed the signed updater download,
verification, installation and relaunch. The new process served `/health`
after the old LaunchAgent exited.

Tauri CLI created a local Apple Silicon app with the 2.12.5 JavaScript API.
The app passed a strict code signature check and its binary returned the
expected version after building with vendored libgit2. The release API
compatibility test rejects the old JavaScript lockfiles. All seven packaging
tests, all 161 frontend tests, and the website route checks passed. The
release-notes override includes the relaunch fix when comparing against
v0.0.197.

## Published v0.0.199

- [Hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/47398870747)
  passed on signed source commit `40b5f8a6`. Tag `v0.0.199` points to
  `1ae0886f`, whose parent is that source commit.
- The [release workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/47398881132)
  succeeded after retrying the Apple Silicon job that GitHub cancelled while
  it was queued. The [GitHub release](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.199)
  contains 32 nonempty assets, including both Snap and both Flatpak builds.
  The Nix pin updated. Package-manager repository publication is disabled in
  the workflow.
- Verified the public updater manifest, SHA-256 digests and detached
  updater signatures for all five platforms. Both macOS apps passed
  strict code signature and stapled notarization checks. The published Apple
  Silicon binary reported `localrouter 0.0.199`.
- [Docker](https://github.com/LocalRouter/LocalRouter/actions/runs/47416124716)
  passed both startup checks. GHCR's `0.0.199`, `v0.0.199`, and `latest`
  tags resolve to the same image index with amd64 and arm64 images.
- The automatic [website deployment](https://github.com/LocalRouter/LocalRouter/actions/runs/47398847614)
  succeeded. The public home page responded after deployment.
