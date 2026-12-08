# Recover resource health and release LocalRouter

## Todo

- [x] Trace startup, periodic, on-failure, and credential-change health paths.
- [x] Bound and coordinate automatic recovery checks for failing providers and MCP servers. Respect provider-specific rate limits and refresh changed credentials promptly.
- [x] Review the plan against the implementation.
- [x] Review coverage and exercise backoff, disabled targets, and explicit refresh.
- [x] Hunt for scheduling races and run local validation.
- [x] Commit and push, run hosted CI on the intended release source, publish the next release, and verify delivery.

## Recovery policy

The startup pass, periodic checks, and failure recovery share a per-resource
probe slot. Provider failures can wake the scheduler, while each resource's
last completed probe determines eligibility. The default failure delays are
30, 60, 120, 240, and 300 seconds. Higher configured delays and provider-specific
quota intervals remain in effect. Successful probes reset the backoff. Enabled
resources that are pending receive an initial check in either health mode.

An authenticated MCP probe updates the shared health cache even when there
are no gateway sessions for the server. A healthy result after an outage can
wake recovery for sessions that use it. Successful MCP and provider sign-in
and saved connection changes use a fresh probe. Ordinary manual refreshes can
reuse a probe that completed while they were waiting. Config edits, removal,
and disabling are checked before publishing a probe result.

## Release

Publish the validated changes together with the upstream MCP session recovery
in `18476be0`. Use the release workflow and verify the resulting tag, desktop
assets, and Docker publication against the intended source.

Local validation passed for the health scheduler, desktop and MCP suites,
workspace Clippy, formatting, TypeScript, frontend regression tests, and the
website build check. The full workspace run stopped at an unrelated WebSocket
proxy timeout. The same test passed on an isolated rerun.
The full workspace rerun then passed all 6,080 executed tests.

[LocalRouter v0.0.203](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.203)
is the latest published release. Its tag points to version bump `d4ca05af`,
whose parent `ae138525` passed
[hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/48121826149).
The [release workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/48121834736)
finished successfully with 32 nonempty assets, including both Snap and
Flatpak architectures. Verified all five updater downloads against their
published hashes and signatures, both macOS bundles against their code
signatures and notarization tickets, and both Nix pin hashes against the
released Debian packages. The Apple Silicon executable reported
`localrouter 0.0.203`. Package-manager publication is disabled in the workflow.

The [Docker workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/48130213637)
passed native startup checks on amd64 and arm64. The `0.0.203`, `v0.0.203`,
and `latest` tags all resolve to
`sha256:1c86c3c517fa111d0141332d6a2c15c566d0397aa9306c44ffd34fe413992df7`.
