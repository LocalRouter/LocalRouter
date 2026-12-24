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
  <img src="website/public/icons/penguin.svg" alt="Linux" width="16" height="16" />&nbsp;Linux (x86_64 &amp; ARM64)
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

```bash
# macOS
brew install --cask localrouter/tap/localrouter

# Windows
winget install LocalRouter.LocalRouter
scoop bucket add localrouter https://github.com/LocalRouter/homebrew-tap
scoop install localrouter

# Arch
yay -S localrouter-bin

# Debian / Ubuntu
curl -fsSL https://packages.localrouter.ai/localrouter.asc \
  | sudo tee /etc/apt/keyrings/localrouter.asc > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/localrouter.asc] https://packages.localrouter.ai/apt stable main" \
  | sudo tee /etc/apt/sources.list.d/localrouter.list
sudo apt update && sudo apt install localrouter

# Fedora / RHEL
sudo dnf config-manager --add-repo https://packages.localrouter.ai/yum/localrouter.repo
sudo dnf install localrouter

# Flatpak (LocalRouter's own repo — like a Homebrew tap)
flatpak install --from https://packages.localrouter.ai/flatpak/localrouter.flatpakref

# Snap
sudo snap install localrouter --classic

# Nix (flake, x86_64-linux / aarch64-linux)
nix run github:LocalRouter/LocalRouter               # try it without installing
nix profile install github:LocalRouter/LocalRouter

# Docker (server without a UI, controlled from a browser or the desktop app)
docker pull ghcr.io/localrouter/localrouter:latest-server
```

Or download an installer directly from
[localrouter.ai/download](https://localrouter.ai/download) — DMG, MSI, NSIS,
`.deb`, `.rpm`, AppImage, `.flatpak` and `.snap` builds are attached to every
[release](https://github.com/LocalRouter/LocalRouter/releases).

When LocalRouter is installed through a package manager it detects this and
disables its built-in updater, so upgrades always flow through the channel you
installed from. See [`packaging/`](packaging/README.md) for how each channel is
published.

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
  -p 127.0.0.1:3625:3625 -p 127.0.0.1:3627:3627 \
  ghcr.io/localrouter/localrouter:latest-server
docker exec localrouter localrouterd token create laptop
```

Then open `https://localhost:3627`, or add that address in the desktop app, and
enter the token.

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
