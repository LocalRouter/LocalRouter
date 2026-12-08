# Update upstream MCP permissions in open sessions

## Todo

- [x] Trace permission changes, session replacement, and open notification streams.
- [x] Reconcile grants and revocations in place and notify each open session.
- [x] Review the plan against the implementation.
- [x] Review coverage and exercise live grant, revoke, and session continuity.
- [x] Hunt for races and validate without building in the target held for cleanup.
- [x] Commit and push the validated changes, then publish and verify the release.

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

## Validation and release

The Marketplace regression confirmed that session-granted servers must stay
visible while the caller's server list catches up. The test now covers applying
a subsequent revocation too. The Linux native Messages integration also exposed
stack growth from nesting the gateway future. Boxing that future preserved the
endpoint's behavior, and the exact integration test passed on rerun.

Formatting passed locally without any Cargo build in the target held for
cleanup. [Hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/48162680650/attempts/2)
passed on source commit `514203c5`, including the entire Rust workspace suite,
the regression tests for live access changes, and the Skills archive test that
failed intermittently in the first attempt.

[LocalRouter v0.0.204](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.204)
is the latest stable release. Tag commit `0998aabe` has the validated source
commit as its parent. The [release workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/48168066548)
completed with 32 nonempty assets, including both Snap and Flatpak architectures.
All five updater downloads matched their hashes and signatures, both macOS
bundles passed signature and notarization verification, and the Apple Silicon
binary reported `localrouter 0.0.204`. Both Nix hashes match the released Debian
packages. The separate package-manager publication job is disabled.

The [Docker workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/48177349676)
verified native startup on amd64 and arm64. The `0.0.204`, `v0.0.204`, and
`latest` image tags all point to
`sha256:75f2c209f963f8b813e3b2601d972d602e29b86bd2bb4658a323ee92aa18c086`.
