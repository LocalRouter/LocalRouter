# Select gateway network interfaces and enable HTTPS

- [x] Preserve the existing primary `server.host` and add explicit additional bind addresses. Keep loopback first when selected and make wildcard binding exclusive.
- [x] Serve the same authenticated gateway on every selected address and port. On bind failure, release all sockets and report which address failed.
- [x] Add interface checkboxes and endpoint URLs to Settings → General. Keep saved addresses visible when disconnected and update the demo.
- [x] Add native TLS to the current gateway TCP port. Keep local HTTP available and require TLS for remote traffic by default when HTTPS is enabled. Preserve the actual peer address for authorization.
- [x] Import PEM certificates and keys, including Tailscale certificates, and generate a dedicated local CA and server certificate for private networks. Show the certificate hostname and trust file without exposing private key contents.
- [x] Verify certificate trust, plaintext policy, streaming and same-port operation on the Tailscale address.
- [x] Review the implementation against the plan and check backward compatibility.
- [x] Review test coverage for multiple sockets, excluded interfaces, bind failure and restart. Verify loopback and Tailscale with an isolated configuration.
- [x] Reread the implementation for bugs and run the applicable workspace and frontend checks.
- [x] Sign, commit and push validated changes.
- [x] Dispatch and monitor CI, the application release and downstream publication.

The default remains loopback. Selecting a Tailscale IPv4 address with loopback leaves the LAN address unbound. If an address is unavailable at startup or restart, the settings report the failed address and the gateway remains stopped until the selection is corrected or the interface returns and the gateway is restarted.

The Host check accepts loopback values, the actual destination IP of the
connection and the configured HTTPS certificate hostname. Clients on other
devices still authenticate with a LocalRouter credential. HTTPS keeps the
socket peer intact for loopback-only routes. Tailscale certificate issuance
and renewal take place on the host. The gateway reads replacement files when
restarted.

Local Clippy, formatting, frontend tests and both builds, packaging regressions,
and the six targeted listener and stream tests passed. An isolated macOS
instance used a PEM certificate and its actual Tailscale interface. It served
HTTP locally and HTTPS on Tailscale on the same port, rejected unauthenticated
API access and the local-only MCP route from the Tailscale address, left the
LAN unbound, and applied both the remote HTTP policy and address changes through
settings reload. The website demo exercised selecting interfaces, generating
a certificate, and copying URLs. The initial workspace run hit a skills
archive lease test failure in unchanged code. The test and its crate passed
on rerun.

The workspace retry passed 6,068 tests with the separately verified lease test
excluded. The v0.0.201 release build was cancelled before publication after
Linux CI showed a stack overflow in the native Messages MCP integration test.
The Host check now decodes the socket information in the existing middleware,
keeping the gateway's original middleware depth. Workspace Clippy and all
116 targeted tests passed after this change. The isolated macOS app passed
the Tailscale and loopback smoke test again.


## Publication

[LocalRouter v0.0.202](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.202)
ships the gateway changes and the provider endpoint relay commit that landed on
master before release. [Hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/47920345000)
passed on source commit `1162b648`, including the native Messages MCP
regression and the same-port HTTP/HTTPS test on Linux. The tag points to
version-bump commit `f60d979f`, whose parent is that source commit.

The [release workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/47925525027)
published 32 nonempty assets, including both Snap and both Flatpak packages,
and updated the Nix pin. All five updater signatures and asset hashes matched.
Both macOS bundles passed signature and notarization validation. The Apple
Silicon binary reported `localrouter 0.0.202`. The package-manager publication
job is disabled in the workflow.

[Docker](https://github.com/LocalRouter/LocalRouter/actions/runs/47930534865)
passed native startup verification on amd64 and arm64. The `0.0.202`,
`v0.0.202`, and `latest` tags resolve to the same multi-architecture image.
The [gateway setup guide](https://localrouter.ai/docs/api-openai-gateway/)
is live.
