# Recover the gateway from temporary bind failures

- [x] Check the production process, configured listeners, and available startup logs.
- [x] Retry unavailable addresses and occupied ports in the background with exponential backoff capped at 60 seconds.
- [x] Reuse the existing server state and publish failure and recovery through the existing status paths. Cancel pending retries on Stop or a new start.
- [x] Review the implementation against the plan.
- [x] Review coverage for backoff, recovery on the same port, cancellation, and permanent failures. Run local validation.
- [x] Reread the changes for lifecycle races and stale status.
- [x] Sign, commit and push the validated changes.

The gateway tries all configured addresses as a group. An unavailable address
or occupied port schedules another attempt after 1, 2, 4, 8, 16, and 32 seconds,
then every 60 seconds. The listener set and port stay fixed. Other startup
errors, including invalid TLS configuration, remain visible and require a
configuration correction or another start request.

Workspace Clippy with warnings denied, formatting, and all 6,086 executed
workspace tests passed on stable Rust. The installed production app returned
HTTP 200 on loopback and CA-verified HTTPS on its Tailscale address.

## Publication

[LocalRouter v0.0.205](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.205)
is the latest stable release. Its tag points to version bump `cd7e6410`,
whose parent `51667a62` passed
[hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/48326241296/attempts/2).
The retry of the lint job recovered from an Ubuntu package mirror error.
GitHub cancelled the first Intel macOS build because no runner picked it up.
The [release rerun](https://github.com/LocalRouter/LocalRouter/actions/runs/48334226604/attempts/2)
reused the successful builds and published 32 nonempty assets, including both
Snap and both Flatpak packages. A duplicate release dispatch was cancelled
before its version bump completed.

All five updater downloads matched their published digests and signatures.
Both macOS bundles passed code signature and notarization checks, and the
Apple Silicon executable reported `localrouter 0.0.205`. The Nix pins match
both published Debian packages. The separate package-manager publication
job was skipped.

[Docker startup verification](https://github.com/LocalRouter/LocalRouter/actions/runs/48353533191)
passed on amd64 and arm64. The `0.0.205`, `v0.0.205`, and `latest` tags
resolve to `sha256:7b8ccb0ed1a57503260d1cd059a918f7eaff5c04d056cce8e91228c6b5f80c12`.
