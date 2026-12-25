# Remote control on the gateway's port

Remote control (the control API and the browser UI) is served by the gateway's
HTTP server under `/control` by default. It can be given a port and network
interfaces of its own instead. Ships after 0.0.209.

## Behavior

- `https://<host>:3625/control/v1/…` is the API, `/control/` the browser UI.
  Both paths are the same on a port of its own, where `/` leads to `/control/`.
- `control.separate` in the settings chooses. Default `false`. The migration to
  version 35 sets it for settings that have remote control turned on or its
  address changed, so saved servers keep their address.
- `localrouterd --control-host/--control-port/--control-tls` imply a port of
  its own.
- Remote control needs an access token as before. From another machine it needs
  HTTPS also when the gateway itself serves plain HTTP: the socket tells TLS
  from HTTP by the first byte. The gateway's certificate is used if it has one,
  else remote control's own.
- The gateway's CORS, client keys and middleware do not apply to `/control`.
- Stopping, restarting or failing to start the gateway does not lock out a
  remote UI: remote control then holds the port alone and answers model
  requests with 503. Open event streams and commands continue across it.

## Steps

- [x] `lr-server`: `PortSharer`, TLS sniffing without a gateway certificate,
      `encrypted` per connection, manager hands the port over
- [x] `lr-config`: `separate`, migration 35
- [x] `lr-core`: shared mode, `/control` paths, HTTPS rule
- [x] UI, types, demo mock, relative asset paths
- [x] `localrouterd`, Docker image, docs
- [x] Tests: Rust, unit, servers and browser UI end to end
- [x] Plan review, test coverage review, bug hunt
- [ ] Release 0.0.210

## Validation

- `cargo test --workspace` on Rust 1.101: 5,679 pass; Clippy and rustfmt clean.
- `npm run test:unit` 211, servers 15, phone UI 9, browser UI 6 (against
  `localrouterd` on the shared port), website `build:check`.
- The desktop app with the built frontend, in a profile of its own: its window
  loads, and models, API and browser UI answer on one port.
- Not done: the Docker image (its release workflow checks the new address),
  Linux and Windows by hand.
