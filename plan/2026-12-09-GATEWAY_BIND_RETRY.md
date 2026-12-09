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
