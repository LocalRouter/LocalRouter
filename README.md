<p align="center">
  <img src="website/public/favicon.svg" alt="LocalRouter" width="80" />
</p>

<h1 align="center">LocalRouter</h1>

<p align="center">
  <strong>Local firewall for LLMs, MCPs, and Skills.</strong>
</p>

<p align="center">
  Centralized credential store with per-client access control. Automatic model failover across providers.<br/>
  Unified MCP gateway aggregating all MCPs and skills. Runtime approval firewall for sensitive operations.<br/>
  Speaks both MCP <code>2026-07-28</code> (stateless) and legacy revisions — and bridges between them,<br/>
  so new clients work with old servers and vice versa.
</p>

<p align="center">
  <img src="website/public/icons/apple.svg" alt="macOS" width="16" height="16" />&nbsp;macOS&nbsp;&nbsp;
  <img src="website/public/icons/microsoft-windows.svg" alt="Windows" width="16" height="16" />&nbsp;Windows&nbsp;&nbsp;
  <img src="website/public/icons/penguin.svg" alt="Linux" width="16" height="16" />&nbsp;Linux (x86_64 &amp; ARM64)&nbsp;&nbsp;
  <img src="website/public/icons/android.svg" alt="Android" width="20" height="12" />&nbsp;Android
</p>

<p align="center">
  <a href="https://localrouter.ai"><strong>Website</strong></a> &bull;
  <a href="https://localrouter.ai/download"><strong>Download</strong></a>
</p>

<p align="center">
<i>Built with Claude and a hammer.</i>
</p>

---

## Install

Download LocalRouter for macOS, Windows, Linux or Android from
[localrouter.ai/download](https://localrouter.ai/download). DMG, NSIS, MSI,
AppImage, `.deb`, `.rpm`, `.flatpak`, `.snap` and Android `.apk` builds are attached to every
[release](https://github.com/LocalRouter/LocalRouter/releases).

```bash
# Nix (flake, x86_64-linux / aarch64-linux)
nix run github:LocalRouter/LocalRouter               # try it without installing
nix profile install github:LocalRouter/LocalRouter

# Docker (server without a UI, controlled from a browser or the desktop app)
docker pull ghcr.io/localrouter/localrouter:latest-server
```

The app updates itself when it was installed from the DMG, an installer or the
AppImage. A `.deb`, `.rpm`, `.flatpak` or `.snap` install tells you about new
versions, and you download them. Nix and Docker upgrade the usual way. See
[`packaging/`](packaging/README.md) for the package managers.

The gateway can keep running without the app: **Settings → Servers → Install as
background service**. A server can also run on another machine (`localrouterd`),
controlled from the desktop app or a browser. See
[Running LocalRouter as a separate server](docs/REMOTE_SERVER.md).

LocalRouter also runs on Android and iOS, both as a server on the phone and to
control one on a computer. See [LocalRouter on a phone](docs/MOBILE.md).

---

## Development

### Prerequisites

- Rust stable (use the same toolchain as CI)
- Node.js 20 (see `.nvmrc`)

### Run

```bash
git clone https://github.com/LocalRouter/LocalRouter.git
cd LocalRouter
npm ci
cargo tauri dev --no-watch
```

### Test & Lint

```bash
cargo test && cargo clippy && cargo fmt
```

### Architecture

Built with Rust (backend) and React (frontend) using Tauri 2.x.

```
crates/
├── lr-server/      # Axum web server, OpenAI-compatible API
├── lr-providers/   # Provider implementations, feature adapters, OAuth
├── lr-router/      # Request routing, rate limiting
├── lr-mcp/         # MCP proxy (STDIO, SSE transports), unified gateway
├── lr-monitoring/  # Metrics collection, dashboards
├── lr-config/      # YAML config, validation, migration
├── lr-catalog/     # Model catalog and pricing
└── ...             # clients, skills, memory, guardrails, and more

src-tauri/src/
├── ui/             # Tauri command handlers, tray
├── launcher/       # App startup wiring
└── updater/        # Self-update

src/
├── components/     # React UI components
└── views/          # Main application views
```

See [AGENTS.md](AGENTS.md) for detailed architecture documentation.

---

## Docker

Two container images are published to GHCR with each release. The server image
runs on any Docker host:

```bash
docker run -d --name localrouter --stop-timeout 60 \
  -v localrouter-home:/home/app \
  -p 127.0.0.1:3625:3625 \
  ghcr.io/localrouter/localrouter:latest-server
docker exec localrouter localrouterd token create laptop
```

Then open `https://localhost:3625/control/`, or add that address in the desktop
app, and enter the token.

The desktop image runs the app itself:

```bash
xhost +SI:localuser:$(whoami)
docker run --rm -it \
  -v /tmp/.X11-unix:/tmp/.X11-unix \
  -v "$(pwd)/localrouter-home:/home/app" \
  -p 3625:3625 \
  -e DISPLAY="$DISPLAY" \
  --device /dev/dri \
  ghcr.io/localrouter/localrouter:latest
```

It needs X11 forwarding, so it works on Linux hosts only. See
[docs/DOCKER.md](docs/DOCKER.md) for full instructions and limitations.

---

## License

[GNU Affero General Public License v3.0](LICENSE)
