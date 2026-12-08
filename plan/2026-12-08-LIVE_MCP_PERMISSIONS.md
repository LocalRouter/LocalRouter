# Update upstream MCP permissions in open sessions

## Todo

- [x] Trace permission changes, session replacement, and open notification streams.
- [x] Reconcile grants and revocations in place and notify each open session.
- [x] Review the plan against the implementation.
- [x] Review coverage and exercise live grant, revoke, and session continuity.
- [ ] Hunt for races and validate without building in the target held for cleanup.
- [ ] Commit and push the validated changes, then publish and verify the release.

Open sessions reconcile the currently requested servers against the live
client grant. Grant additions pass through the existing per-session
attachment path. Revocations detach the transport and remove its routing,
subscriptions, and indexed catalog entries. List changes use session-scoped
notifications on the established streams. Upstream availability and permission
changes share recovery serialization.

Validation runs on an isolated GitHub Actions branch while the local Cargo
target is held for cleanup. The regression tests cover two idle sessions,
retained upstream transport identity, an open stdio bridge, and a stateless
client that subscribes before sending any discovery requests.
