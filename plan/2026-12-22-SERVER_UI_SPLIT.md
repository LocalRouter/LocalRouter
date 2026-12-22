# Server / UI Split: Headless Core with Built-in or Remote UI

## Goal

Run the LocalRouter core (gateway, router, providers, MCP, monitoring, config)
separately from the desktop UI, so that:

- **Built-in mode** (default, today's behaviour): the desktop app starts the
  core in-process and the UI drives it over Tauri IPC. No regression, no new
  ports, no new network exposure.
- **Remote mode**: the desktop app starts *no* core. It connects to a
  LocalRouter daemon (`localrouterd`) on another machine — or on the same
  machine as a background service — and controls it over an authenticated
  control API.
- **Headless**: `localrouterd` runs without a webview, tray or display (Linux
  servers, Docker, a home-lab box with a GPU, a launchd/systemd service).

The same React UI serves both modes; it does not know which one it is in,
except where the host machine matters (file paths, opening a browser, OAuth
callbacks).

## Status: implemented (phases 0–7)

The rest of this document is the design as planned. Where the implementation
differs, this section is right. User guide: `docs/REMOTE_SERVER.md`.

**Crates**

- `crates/lr-core` is the server without a UI: startup, shutdown, commands,
  tray model, approvals, the MCP bridge and the control API. `Core::start`
  and `Core::shutdown` are the whole lifecycle. It has its own small stand-in
  for Tauri's `AppHandle` / `State` / `Emitter` (`host.rs`), so command bodies
  moved unchanged. There is no `HostBridge`: what needs the UI's machine is a
  command of the desktop app instead.
- `crates/lr-core-macros` has `#[command]` and `command_table!`. The table in
  `crates/lr-core/src/commands.rs` names every server command under the
  grants it needs, so a command cannot be reachable without one.
- `crates/lr-control` holds the wire protocol and the client, not the
  handlers.
- `crates/localrouterd` is the daemon.

**Transport**

- Events are lines of JSON on an ordinary HTTP response, not a WebSocket: one
  direction is enough, and it needs no other protocol through proxies.
- There is no scope table and no `@/lib/backend` wrapper. The desktop app's
  invoke handler takes its own commands and passes every other name to the
  active server, so no frontend call changed.
- A failed sign-in is not rate limited: tokens are 256 random bits. The
  control address limits connections per machine and in total.
- What a call needs because of its arguments (choosing a program to run,
  sending a stored key to another address) is in `api/grants.rs`.
- Changing commands are not written to an audit log.
- A certificate of your own is not supported; the self-signed one is pinned
  by fingerprint. Plain HTTP works only from the same machine.
- Grants: `read`, `monitor`, `configuration`, `providers`, `intercept`,
  `manage`, `secrets`.
- Port 3627 (debug builds 33627). Off by default in the app, always on in
  `localrouterd`.

**Desktop app**

- `src-tauri/src/backend/` owns the active server, the saved ones
  (`ui-connection.yaml`, tokens in the keychain) and reconnecting. The app
  opens on the server used last; there is no separate "default at launch".
- Opening the app while it runs shows its window (`instance.rs`). A second
  process could not start a server on the same configuration.
- A switch does not relaunch the app when the built-in server is slow to
  stop.
- `relay.rs` forwards a loopback address with a secret path to the remote
  gateway for Try It Out, and catches the browser's return from a sign-in and
  hands it to the server. If that port is taken, the user pastes the address
  the browser ended on.
- A local service is found through its endpoint file in the config directory
  rather than by probing a port; its owner needs no token.
- When a connection returns, approvals that the server no longer has are
  ended.

**Browser UI (phase 7)**

- The control address serves the same frontend. `src/browser/` stands in for
  Tauri: sign-in with a token, commands and events over the control API,
  approvals as frames in the page. What belongs to the desktop app is hidden.

**Answers used for the open questions**: a separate control port; several UIs
at once, the first answer to an approval counts; the browser UI is included.
Not decided and not built: shipping `localrouterd` in the desktop bundle with
"Install as background service". `docs/REMOTE_SERVER.md` and
`packaging/service/` describe the manual installation.

**Not verified here** (needs the release pipeline or another machine): signed
and notarized `localrouterd` archives, the Windows and Linux builds, the Docker
image, the Nix package, and the systemd and launchd units.

## Current state (measured 2026-12-22)

- **Commands**: 398 `#[tauri::command]` functions in `src-tauri/src/ui/commands*.rs`;
  the frontend invokes 357 distinct command names from 122 files that import
  `@tauri-apps/api/core`.
- **Events**: ~30 distinct event names emitted from Rust (`config-changed`,
  `clients-changed`, `llm-log-entry`, `mcp-log-entry`, `health-status-changed`,
  `push-approvals-changed`, `open-*` navigation events, …). The frontend listens
  through `src/hooks/useTauriListener.ts`.
- **Tauri leaks into the core crates**: `tauri` is a dependency of `lr-config`,
  `lr-server`, `lr-providers`, `lr-monitoring`, `lr-compression`,
  `lr-marketplace`, `lr-skills` and (optionally) `lr-guardrails`. They hold an
  `Option<tauri::AppHandle>` only to call `.emit(...)`
  (`lr-server/src/state.rs`, `lr-config/src/lib.rs`, `lr-monitoring/src/logger.rs`,
  `lr-providers/src/health_cache.rs`, …). Any binary linking them links Tauri.
- **Startup is inside the Tauri `setup` closure**: `src-tauri/src/main.rs`
  (2,731 lines) builds some managers before `.setup()` (line ~150–728) and most
  of the rest inside it (~728–2222), including `AppState` (~1521), background
  tasks, MCP server startup and `app.manage(...)` registration. There is no
  reusable "start the core" function.
- **119 command signatures take an `AppHandle`**; most use it only to emit
  events or reach managed state, a minority open windows, tray, dialogs or
  URLs.
- **Approval popups** (firewall, sampling, elicitation) are created from Rust
  with `WebviewWindowBuilder` (`main.rs`, `ui/commands.rs`, `ui/tray.rs`).
- **Try It Out** and MCP test clients call the gateway directly with `fetch`
  (`src/lib/openai-client.ts`, `src/lib/mcp-client.ts`) on the local address.
- **Docker** today wraps the Linux AppImage and needs a forwarded X11 socket
  just to get the server running (`Dockerfile` header). A headless daemon
  removes that entirely.
- **Precedents to reuse**: the website demo already runs the real frontend
  outside Tauri by intercepting `invoke` with `mockIPC`
  (`website/src/components/demo/TauriMockSetup.ts`); `admin_mcp` already
  exposes management operations to remote MCP clients with scoped grants
  (`AdminMcpAccess`: configuration / manage / providers / monitor / intercept).

## Target architecture

```
                 ┌──────────────────────── lr-core (new crate) ───────────────────────┐
                 │ CoreServices::start(config_dir, EventSink, HostBridge) -> Core      │
                 │   config, clients, providers, router, MCP gateway, monitoring, ...  │
                 │ lr-control (new crate): transport-agnostic command handlers         │
                 │   dispatch(name, json, ctx) -> json      + typed EventBus           │
                 └───────────────▲─────────────────────────────────────▲──────────────┘
                                 │ in-process                          │ in-process
         ┌───────────────────────┴──────────┐            ┌─────────────┴─────────────────┐
         │ Desktop app — Built-in mode      │            │ localrouterd (no Tauri)        │
         │ Tauri commands = thin wrappers   │            │ gateway listener (as today)    │
         │ Tauri events  = EventSink impl   │            │ control listener: /control/v1  │
         └──────────────────────────────────┘            │   POST invoke/{command}        │
                                                         │   GET  events (WebSocket)      │
         ┌──────────────────────────────────┐   HTTPS/   │   GET  info (version, scopes)  │
         │ Desktop app — Remote mode        │──WSS──────▶│ admin-token auth, TLS pinned   │
         │ no core; Rust-side RemoteClient  │            └────────────────────────────────┘
         │ forwards core commands, relays   │
         │ events as local Tauri events;    │
         │ host commands stay local         │
         └──────────────────────────────────┘
```

### Key decisions (recommended)

1. **One command implementation, two transports.** Command bodies move into a
   transport-agnostic `lr-control` crate with a single `dispatch` table. The
   Tauri commands and the HTTP control API are both generated from it, so the
   two transports cannot drift. A proc-macro (`#[control_command(scope = ...)]`)
   generates the Tauri wrapper, the dispatch entry, and a generated list of
   command names + scopes used by tests and by the frontend.
2. **Remote calls go through the desktop app's Rust side, not browser `fetch`.**
   In Remote mode the frontend still calls `invoke`; a frontend transport
   wrapper sends core commands to a single Tauri command
   (`remote_invoke { command, args }`) and Rust forwards them. This keeps the
   restrictive CSP unchanged (no dynamic `connect-src`), keeps the admin token
   in the OS keychain instead of JS memory, and lets Rust pin the TLS cert.
   Events from the daemon's WebSocket are re-emitted as ordinary Tauri events,
   so every `useTauriListener` call keeps working untouched.
3. **Separate control listener, off by default.** The control API is full
   administrative control (provider keys, secrets, launching coding agents =
   code execution on the daemon host). It does not share the gateway port,
   which users commonly expose to their LAN for clients. Default bind
   `127.0.0.1`, disabled unless enabled in config or by `localrouterd`
   first-run; non-loopback binds require TLS.
4. **Switching servers happens in the running app, without a process
   restart.** A server switcher in the UI (see "Server switcher") moves
   between Built-in and any saved remote server. Switching tears down the
   current backend (shuts down the in-process core via `Core::shutdown()`,
   or disconnects the `RemoteClient`), brings up the new one, then reloads
   the webview so no view keeps state from the previous server. If the
   built-in core does not shut down within a timeout (ports or the
   config-dir lock not released), the app falls back to a full relaunch into
   the chosen server.
5. **Separate binary for the daemon.** The Tauri binary dynamically links
   WebKitGTK on Linux and cannot start on a box without it, so a `--headless`
   flag is not enough. `localrouterd` is a new workspace binary with no Tauri
   dependency. The desktop bundle may also ship it later (for "run as
   background service" on the same machine).

### Command scopes

Every command gets exactly one scope; a test fails if any registered command
or any frontend `invoke` name is unclassified.

| Scope | Runs on | Examples |
|-------|---------|----------|
| `core` | daemon (or in-process core) | clients, providers, strategies, MCP servers, monitor, metrics, usage, skills, config, secret store, local models, engines, coding agents, reverse proxy |
| `host` | the UI machine, always local | open URL, file/folder pickers, reveal in Finder, window/popup management, tray, clipboard, app updater, autostart, UI state |
| `split` | core does the work, host finishes it | OAuth start (core builds the flow, host opens the browser), "show approval popup" (core raises it, host renders it), downloads with progress |

Core commands are additionally tagged with an admin grant reusing
`AdminMcpAccess` categories (`configuration`, `manage`, `providers`,
`monitor`, `intercept`) plus a new `secrets` grant for anything that returns
plaintext secrets (reveal redacted secret, export keys). Admin tokens carry a
grant set, so a read-only "monitor" dashboard token is possible.

## Server switcher

The user picks which server the UI controls from a switcher that is always
visible, not buried in Settings.

### Where it appears

- **Sidebar header** (`src/components/layout/sidebar.tsx`): a Radix
  `DropdownMenu` trigger showing the current server's name and connection
  state (connected / reconnecting / offline), using lucide icons (`Monitor`
  for Built-in, `Server` for a remote server; no invented logos). Menu:
  - **Built-in** (this app's own core)
  - Saved servers, each with name, address and status dot
  - Detected local server (see below), when one is found and not yet saved
  - **Add server…** → dialog
  - **Manage servers…** → Settings → Servers
- **Tray menu** (`src-tauri/src/ui/tray_menu.rs`): a "Server: <name>"
  submenu with the same entries, so switching works without opening the
  window. Keep the winXP demo tray (`src/WinXP/Footer/TrayMenu.js`) in sync.
- **Settings → Servers**: list of saved servers with edit, remove, test
  connection, re-pin certificate, rotate token; and "Default at launch"
  (last used, or a specific entry).
- **Command palette** (`src/components/layout/command-palette.tsx`):
  "Switch server: <name>" entries.

### Switching flow

1. The user picks an entry. If the target needs credentials not yet stored,
   the Add/Edit dialog opens first.
2. The app checks the target **before** tearing anything down
   (`GET /control/v1/info`: reachable, token valid, protocol compatible,
   grants). On failure it stays on the current server and shows why.
3. A Radix `AlertDialog` confirms when the switch stops something visible:
   leaving Built-in stops this app's gateway, so local clients pointed at
   it lose their connection unless the target serves the same address.
4. Tear down → bring up → webview reload (decision 4). The choice is saved
   in the desktop-only `ui-connection.yaml`, so the next launch opens on the
   same server.
5. While connected to a remote server, the built-in core is **not running**:
   no gateway port, no background tasks, no config-dir lock held.

### Remote server on the same machine

A remote server may be a `localrouterd` running on this machine (a
background service, or a second instance under another config dir). It is
treated like any remote server, with these conveniences and guards:

- **Detection.** When the switcher opens, the app probes only the default
  loopback control address (`127.0.0.1:<control port>`) and offers
  "LocalRouter service on this machine" if `info` answers. Loopback only,
  on user action only, so the privacy policy is unaffected. No LAN
  discovery.
- **Pairing without copy/paste.** `localrouterd` writes a local admin token
  to `<its config dir>/control-token` with `0600` permissions (Windows:
  owner-only ACL). If the desktop app runs as the same OS user, it reads the
  file and pairs in one click. Otherwise the user pastes a token as for any
  remote server.
- **No TLS on loopback.** Plain HTTP is allowed only for `127.0.0.1` / `::1`.
- **Shared config dir.** If the local service uses the same config dir as
  Built-in (`~/.localrouter`), the two can never run at the same time: the
  config-dir lock (problem 12) stops that. The switcher shows Built-in as
  unavailable while the service holds the lock ("The LocalRouter service on
  this machine is using this configuration — connect to it, or stop it to
  use Built-in"). The same applies to the gateway port: Built-in and a
  local service both default to 3625, and the switcher reports the clash
  instead of failing at bind time.
- **Moving from Built-in to a local service** with the same config dir is
  the natural path for "run LocalRouter in the background without the app":
  switch, then the app only acts as a UI. Clients keep working because the
  service serves the same gateway address from the same config.

## Remote-mode problems to solve explicitly

1. **Authentication.** Admin tokens: 256-bit random, generated on the daemon
   (`localrouterd token create --grants ...` and a UI flow on the daemon's own
   UI when available), stored hashed in config, shown once. Constant-time
   compare, failed-auth rate limiting, revocation, per-token last-used. The
   desktop app stores its token in the keychain. Token management is itself a
   `manage`-scoped command.
2. **Transport security.** Loopback: plain HTTP allowed. Non-loopback: TLS
   required — the daemon generates a self-signed cert on first run and prints
   its SHA-256 fingerprint; the desktop pins that fingerprint when connecting
   (trust-on-first-use with an explicit confirm dialog). Allow a user-supplied
   cert/key for users with their own CA. Document SSH tunnel / Tailscale as
   alternatives.
3. **Protocol versioning.** `GET /control/v1/info` returns app version,
   control-protocol version, command list and the token's grants. The UI
   refuses to connect on a major mismatch and shows "update the daemon/app".
   Commands the daemon lacks are hidden/disabled rather than erroring.
4. **Events over the network.** High-volume events (`llm-log-entry`,
   `mcp-log-entry`, `client-activity`) are coalesced per interval on the
   WebSocket with bounded buffers; on overflow the client gets a `resync`
   event and refetches. Reconnect with backoff; on reconnect the UI refetches
   views (emit a synthetic `config-changed`-style `remote-reconnected`).
5. **Approval popups.** The core no longer creates windows. It emits
   `approval-requested { kind, request_id }` (firewall / sampling /
   elicitation); each connected UI (built-in or remote) opens its own popup.
   First response wins (the request id already dedupes); other UIs close
   theirs on `firewall-approval-ended`. With no UI connected, existing
   timeout and push-relay behaviour applies unchanged.
6. **OAuth flows.** Callbacks currently target a loopback listener on the
   machine running the core. In Remote mode the browser runs on the UI host.
   Plan: the desktop app opens a temporary loopback callback listener on the
   UI host for the redirect, then forwards `code` + `state` to the daemon via a
   `split` command. Fallback for providers that pin the redirect port: a
   "paste the redirect URL" field. Device-code flows work unchanged.
7. **File paths.** Pickers return UI-host paths, which are meaningless to the
   daemon. Classify every path-taking command; in Remote mode replace pickers
   with a text field plus a `core` `list_dir` browser command (restricted to
   the daemon user's home and configured roots), or upload where the command
   consumes file contents (skills zip, CA bundles, TLS certs).
8. **Host-bound features that run on the daemon host.** Coding-agent launch,
   CA trust install, reverse proxy port binding, shell PATH probe, local
   models/engines (GPU) all correctly act on the daemon host. The UI labels
   them "on <daemon hostname>" in Remote mode. Anything needing an
   interactive OS prompt (polkit, keychain unlock, admin password) fails with
   the existing "run these commands" instructions when headless.
9. **Try It Out / MCP test client.** These `fetch` the gateway directly. In
   Remote mode they target the daemon's gateway URL (from `info`); to keep
   CSP static, the desktop app runs a loopback forwarder to the remote
   gateway for these panels only. "How to connect" snippets show the
   daemon's real gateway URL, not the forwarder.
10. **Tray.** Stays in the desktop app. Its data (status, usage graph,
    quick toggles) comes through the same command/event layer, so it works in
    both modes. `localrouterd` has no tray.
11. **Updates.** The desktop updater updates only the app. The daemon updates
    through its package (Docker tag, Homebrew/apt, nix flake, release
    tarball); `info` exposes the daemon version so the UI can show "daemon
    outdated".
12. **Config-dir ownership.** Two cores on one config dir corrupt state. Add an
    exclusive lock file in the config dir taken by whichever process starts
    the core (built-in app or daemon); the loser exits with a clear message.
    This also guards today's accidental double launches.
13. **Privacy policy.** Remote mode connects only to a user-configured
    address after an explicit user action. No discovery broadcast (mDNS etc.)
    in this plan. No telemetry. CSP unchanged.

## Phases

Each phase ships independently and leaves Built-in mode fully working.

### Phase 0 — Decouple core crates from Tauri

**Status: implemented.** `crates/lr-events` provides `EventSink`,
`EventSinkExt::emit` (serializes with `serde_json::to_string`, as Tauri's
`Emitter::emit` does), the shared late-bound `EventSlot`, and
`RecordingSink` for tests. The desktop's `ui::event_sink::TauriEventSink`
forwards with `Emitter::emit_str`, so webview payloads are byte-identical.
`set_app_handle` became `set_event_sink` on `ConfigManager`, `SkillManager`,
`AppState`, `SseConnectionManager`, `AccessLogger`, `McpAccessLogger` and
`HealthCacheManager`; `CompressionService::download` takes an optional sink.
`ConfigManager` keeps a plain `Option` (clones taken before the sink is
attached still do not emit). The unused marketplace handle and the unused
`lr-guardrails/tauri-support` feature are gone. The guard is the
`lr-events` integration test `core_crates_do_not_depend_on_a_ui_framework`,
which scans every `crates/*/Cargo.toml`.

- New `lr-events` (or module in `lr-types`): `EventSink` trait
  (`emit(name, serde_json::Value)`), plus a typed `CoreEvent` enum listing the
  ~30 events with their payload types.
- Replace every `Option<tauri::AppHandle>` used for emitting in `lr-config`,
  `lr-server`, `lr-providers`, `lr-monitoring`, `lr-compression`,
  `lr-marketplace`, `lr-skills`, `lr-guardrails` with `Arc<dyn EventSink>`.
- Remove `tauri` from those crates' `Cargo.toml`, guarded by a test that
  fails if any `crates/*/Cargo.toml` declares or enables it.
- Desktop provides `TauriEventSink(AppHandle)`; tests use a recording sink.

### Phase 1 — Extract core startup (`lr-core`)

- Move all manager construction, background tasks, MCP server startup and
  `AppState` assembly out of `main.rs` / the `setup` closure into
  `lr_core::CoreServices::start(opts) -> Core` and `Core::shutdown()`.
- `HostBridge` trait for the few things the core needs from a host: open a
  URL, raise an approval (now an event), request restart. Desktop implements
  it with Tauri; the daemon implements it with logging/no-op.
- `main.rs` becomes: parse CLI → start core → register `app.manage(...)`
  handles from `Core` → tray/windows.
- Config-dir lock file (problem 12).

### Phase 2 — Transport-agnostic command layer (`lr-control`)

- `#[control_command(scope = core|host|split, grant = ...)]` proc-macro:
  generates the Tauri command wrapper, a dispatch entry
  (`name → fn(ControlCtx, Value) -> Result<Value, ControlError>`), and a
  generated registry (names, scopes, grants).
- Migrate the command files one at a time (`commands_clients.rs`,
  `commands_providers.rs`, …). Bodies take `&ControlCtx` (handles from
  `Core`) instead of `State<'_, T>` / `AppHandle`.
- Host commands stay in `src-tauri/src/ui/` and are only registered with
  Tauri.
- Convert window-creating approval code to `approval-requested` events with
  a desktop-side listener that opens the popup (problem 5).
- Tests: every registered command has a scope; every frontend `invoke` name
  (extracted from `src/` by a script) exists in the registry; Tauri wrapper
  and dispatch produce identical output for a sample of commands.

### Phase 3 — `localrouterd` and the control API

- New binary crate (`daemon/` or `crates/lr-daemon`), no Tauri. CLI:
  `localrouterd run`, `token create|list|revoke`, `tls fingerprint`,
  `--config-dir`, `--control-bind`, `--gateway-bind`.
- Axum control router: `POST /control/v1/invoke/{command}`,
  `GET /control/v1/events` (WebSocket, coalescing, resync),
  `GET /control/v1/info`. Admin-token middleware with grants; TLS with
  self-signed cert generation; failed-auth rate limiting; audit log of
  mutating commands into the existing monitoring log.
- Config: `control: { enabled, bind, port, tls: {cert, key} }` with
  migration in `lr-config`.
- Not listed in the public OpenAPI spec (it's an internal admin protocol);
  document it in `docs/`.

### Phase 4 — Desktop Remote mode and server switcher

- Saved servers in a desktop-only `ui-connection.yaml` (name, URL, pinned
  fingerprint, default-at-launch, last used); tokens in the keychain.
  `host` commands: `list_servers`, `add_server`, `update_server`,
  `remove_server`, `test_server`, `detect_local_server`, `switch_server`,
  `get_active_server` (TypeScript types + demo mocks per AGENTS.md).
- `BackendController` in the desktop Rust side owns the active backend
  (`Builtin(Core)` or `Remote(RemoteClient)`) and performs switches:
  pre-flight check → teardown → bring-up → webview reload, with the
  relaunch fallback (decision 4). Tray and windows read the active backend
  from it.
- Switcher UI: sidebar dropdown, tray submenu, Settings → Servers, command
  palette entries (see "Server switcher").
- Local service detection and `control-token` file pairing; shared
  config-dir / port clash reporting.
- Rust `RemoteClient`: HTTP + WebSocket client, TLS pinning, reconnect,
  re-emits remote events as Tauri events, exposes `remote_invoke`.
- Frontend: `src/lib/backend.ts` exporting `invoke` that routes by scope
  (generated table): Built-in → Tauri `invoke`; Remote → `core` via
  `remote_invoke`, `host` local, `split` via helpers. Codemod the 122 files to
  import from `@/lib/backend`; add an ESLint rule banning direct
  `@tauri-apps/api/core` imports outside it. The website demo's `mockIPC`
  keeps working because the wrapper still calls Tauri `invoke` underneath.
- Connection status indicator + "Disconnected — retrying" banner; version
  mismatch screen; hide/disable commands missing on the daemon.

### Phase 5 — Remote UX gaps

- OAuth callback relay + paste-URL fallback (problem 6).
- Path pickers → daemon-side browser / upload (problem 7).
- "On <daemon host>" labelling for host-bound features (problem 8).
- Try It Out loopback forwarder and remote-aware connect snippets (problem 9).

### Phase 6 — Packaging

- `release.yml`: build `localrouterd` for linux-x64/arm64, macOS, Windows;
  attach tarballs.
- Replace the AppImage+X11 `Dockerfile` with a slim daemon image
  (`docker-entrypoint.sh` writes `control.enabled` + gateway bind, prints the
  first admin token and TLS fingerprint to the log once). Update
  `docs/DOCKER.md`, `docker.yml`.
- systemd unit and launchd plist examples; nix flake `localrouterd` output.

### Phase 7 (optional, later) — Browser UI served by the daemon

- `localrouterd` serves the built frontend at `/` on the control listener;
  a third frontend transport (`fetch` + WebSocket, token from a login page,
  cookie session). Host commands degrade (no tray, no pickers, OAuth via
  paste). Separate plan when needed.

## Testing

- Unit: event sink, dispatch registry, scope/grant classification, token
  auth (valid/invalid/revoked/insufficient grant), coalescing + resync,
  config migration, lock file.
- Integration (Rust): start `CoreServices` + control router in-process, drive
  representative commands over HTTP, assert events over WebSocket; parity
  test Tauri wrapper vs dispatch.
- Frontend: transport wrapper routing table, reconnect banner, switcher
  states (connected / reconnecting / offline / Built-in unavailable).
- Switching: Built-in → remote → Built-in repeatedly without leaking ports,
  tasks or the config lock; failed pre-flight leaves the current server
  untouched; shutdown timeout triggers relaunch; local service on the same
  config dir blocks Built-in with the right message; `control-token` pairing
  for same user and refusal for another user.
- Manual: Built-in mode regression pass across all views; Remote mode against
  a Linux daemon in Docker (clients, providers, OAuth provider, MCP OAuth,
  firewall popup, Try It Out, monitor stream, coding agent launch on daemon).
- Checks per AGENTS.md: clippy/fmt/test on stable, `npm run test:unit`,
  `npm run build`, `npm --prefix website run build:check` (shared `src/`
  changes), packaging tests for Docker/release script changes.

## Open questions for the user

1. Control API on a **separate port** (recommended) or under `/control` on
   the gateway port (simpler single-port Docker)?
2. Should one daemon accept **multiple concurrent UIs** (recommended: yes,
   first-answer-wins for approvals) or one at a time?
3. Is the optional **browser UI** (Phase 7) wanted soon, or is desktop-only
   remote control enough for now?
4. Since a remote server can be on the same machine: should the desktop
   bundle **ship `localrouterd`** and offer "Install as background service"
   (launchd / systemd user unit / Windows service) from the switcher, or
   should users install the service separately?
   **Decided and built**: the app installs a service that runs its own
   program, see [2026-12-22-BACKGROUND_SERVICE.md](2026-12-22-BACKGROUND_SERVICE.md).

## Execution steps

### First steps (before any code)

1. Create a todo list with one task per phase step above.
2. Save the plan to `./plan/` (this file).

### Final steps (after implementation)

1. **Plan Review** — compare the implementation with this plan; implement
   anything missed (every problem 1–13, every phase item).
2. **Test Coverage Review** — cover all new/modified code: auth failure
   paths, grant checks, reconnect/resync, unclassified-command test, lock
   contention, OAuth relay, path handling.
3. **Bug Hunt** — re-read with fresh eyes for races (event ordering vs
   command responses, reconnect during an in-flight command, two UIs
   answering one approval), token leaks into logs, TLS pinning bypasses,
   path traversal in `list_dir`, and Built-in mode regressions.
4. **Commit and push** — commit validated work per phase with Conventional
   Commits and push to the upstream branch.
