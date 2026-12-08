# Recover upstream MCP connections in open client sessions

## Todo

- [x] Trace idle recovery, notification delivery, and OAuth credential changes.
- [x] Make completed browser login invalidate old upstream connections and prompt targeted recovery. Let explicit health retry bypass cooldown for failed connections.
- [x] Ensure HTTP event stream failures can drive recovery and session-bound GET streams can start after initialization.
- [x] Advertise the gateway’s own list-change support to clients, including when an upstream is unavailable.
- [x] Review the plan against the implementation.
- [x] Review test coverage and exercise idle recovery and browser reauth with multiple open sessions.
- [x] Hunt for bugs in retry, permission, and teardown handling. Run local validation.
- [x] Commit and push validated work.

## Recovery behavior

Browser login advances a per-server generation. The gateway checks the
generation saved with each upstream transport, rebuilds stale connections, and
keeps last-known discovery scoped to the current login. The explicit health
retry clears the retry delay for that server in eligible open sessions.

Legacy Streamable HTTP opens the notification GET with the upstream session ID
when initialization is required. Expired or exhausted streams become eligible
for recovery. A successfully resumed stream tells clients to re-list catalogs
that may have changed during the interruption.

The focused regressions cover background recovery, OAuth rotation in two
authorized sessions, notification delivery over the open stdio bridge, and
re-establishing resource subscriptions.

Stable Rust workspace tests, Clippy with all targets, and formatting checks
passed. TypeScript command interfaces and demo mocks retain the existing wire
format, and the TypeScript check passed.
