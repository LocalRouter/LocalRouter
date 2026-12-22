# Running LocalRouter in Docker

LocalRouter ships two container images, for linux/amd64 and linux/arm64:

| Image | Contains | Runs on |
| ----- | -------- | ------- |
| `ghcr.io/localrouter/localrouter:latest-server` | The server without a UI. A browser or the desktop app controls it. | any Docker host |
| `ghcr.io/localrouter/localrouter:latest` | The desktop app (the Linux AppImage). | Linux hosts with an X11 display |

Both also have a tag per release, such as `0.1.0-server` and `0.1.0`.

# Server image

## Quick start

```bash
docker run -d --name localrouter --hostname localrouter \
  --restart unless-stopped --stop-timeout 60 \
  -v localrouter-home:/home/app \
  -p 127.0.0.1:3625:3625 \
  -p 127.0.0.1:3627:3627 \
  ghcr.io/localrouter/localrouter:latest-server
```

Create an access token. It is printed once:

```bash
docker exec localrouter localrouterd token create laptop
```

Show the fingerprint of the server's certificate:

```bash
docker exec localrouter localrouterd info
```

Then do one of these:

- Open `https://localhost:3627` in a browser. The browser warns about the
  self-signed certificate. Compare the certificate's SHA-256 fingerprint with
  the one above, continue, and enter the token.
- In the desktop app, open **Settings → Servers**, choose **Add server**, and
  enter `https://localhost:3627` and the token.

The OpenAI-compatible API is at `http://localhost:3625`.

[REMOTE_SERVER.md](REMOTE_SERVER.md) explains tokens, permissions and
connecting in detail.

## Access from other machines

The commands above publish both ports to the Docker host only. To reach them
from other machines, leave out `127.0.0.1:` and use the host's address, for
example `https://192.168.1.20:3627`. The address in the container's log is the
container's own, which other machines cannot reach.

| Port | Use |
| ---- | --- |
| 3625 | Gateway: the OpenAI-compatible API and MCP, for the apps that use models. |
| 3627 | Control address: for the desktop app and the browser UI. HTTPS and an access token are required. |

The control port gives full control over the server. Publish it no wider than
you need. The gateway port uses plain HTTP unless HTTPS is set up in the
server's settings.

## Docker Compose

```yaml
services:
  localrouter:
    image: ghcr.io/localrouter/localrouter:latest-server
    hostname: localrouter
    restart: unless-stopped
    stop_grace_period: 60s
    ports:
      - "127.0.0.1:3625:3625"
      - "127.0.0.1:3627:3627"
    volumes:
      - localrouter-home:/home/app

volumes:
  localrouter-home:
```

`docker compose exec localrouter localrouterd token create laptop` creates a
token.

## Settings, data and secrets

Everything is in `/home/app/.localrouter`: settings, the certificate, metrics
and `secrets.json` with your API keys in plain text. Back up and protect the
volume accordingly. The certificate and its fingerprint stay the same as long
as the volume does.

The server runs as uid and gid 1000. A bind-mounted folder must be writable by
that user:

```bash
mkdir -p ./localrouter-home && sudo chown 1000:1000 ./localrouter-home
docker run ... -v "$(pwd)/localrouter-home:/home/app" ...
```

On first start the container writes `server.host: 0.0.0.0` to `settings.yaml`,
so that the published gateway port works. `LOCALROUTER_CONTROL_HOST=0.0.0.0`,
set in the image, does the same for the control address; it cannot be changed
from the UI. `LOCALROUTER_KEYCHAIN=file` selects `secrets.json`, because a
container has no system keyring.

The server stops its MCP servers and coding agents when the container stops.
That can take longer than Docker's default of 10 seconds, hence
`--stop-timeout 60`.

## MCP servers and coding agents

MCP servers over STDIO, skills and coding agents run inside the container. The
image does not contain Node.js, Python or Git. Add what they need in an image
of your own:

```dockerfile
FROM ghcr.io/localrouter/localrouter:latest-server
USER root
RUN apt-get update \
    && apt-get install -y --no-install-recommends git nodejs npm \
    && rm -rf /var/lib/apt/lists/*
USER app
```

Mount the folders they work on, for example `-v "$HOME/projects:/projects"`.

To reach a model server on the Docker host, such as Ollama, use
`http://host.docker.internal:11434`. On Linux, also pass
`--add-host host.docker.internal:host-gateway`.

## Building the server image

```bash
docker build -f Dockerfile.server -t localrouter-server .
```

This packages the latest release. `SERVER_URL_AMD64`, `SERVER_URL_ARM64` and
the matching `SERVER_SHA256_*` build arguments select another
`localrouterd-<version>-linux-<arch>.tar.gz` release archive.

# Desktop image

This image runs the desktop app, so the app's window opens on the Docker
host's display.

> **Linux hosts only.** The app's window needs an X11 display server. Docker
> Desktop on macOS and Windows does not expose `/tmp/.X11-unix`, so the app
> cannot start there. Use the server image on those hosts.

## Desktop quick start

```bash
# Allow X11 connections from your local user only
xhost +SI:localuser:$(whoami)

# Persistent config / secrets / logs
mkdir -p ./localrouter-home

docker run --rm -it \
  -v /tmp/.X11-unix:/tmp/.X11-unix \
  -v "$(pwd)/localrouter-home:/home/app" \
  -p 3625:3625 \
  -e DISPLAY="$DISPLAY" \
  --device /dev/dri \
  ghcr.io/localrouter/localrouter:latest
```

The API is now reachable from the host at `http://localhost:3625`. The
container's entrypoint writes `server.host: 0.0.0.0` to `settings.yaml` on
first boot so the port is reachable across the container network boundary
without manual editing.

## Why these flags

| Flag | Why |
| ---- | --- |
| `-v /tmp/.X11-unix:/tmp/.X11-unix` | Shares the host's X11 socket so the webview can render. |
| `-e DISPLAY=$DISPLAY` | Tells GTK which display to connect to. |
| `--device /dev/dri` | GPU access for hardware-accelerated rendering. Some systems also need `--group-add` for the `video` and `render` groups — see "GPU access" below. |
| `-v ./localrouter-home:/home/app` | Persists `~/.localrouter/` (config, secrets, logs) across restarts. |
| `-p 3625:3625` | Exposes the OpenAI-compatible API. |
| `xhost +SI:localuser:$(whoami)` | Authorizes connections from your local user — narrower than `xhost +local:docker`. |

## GPU access (if you see GL errors)

```bash
VIDEO_GID=$(getent group video | cut -d: -f3)
RENDER_GID=$(getent group render | cut -d: -f3)

docker run --rm -it \
  -v /tmp/.X11-unix:/tmp/.X11-unix \
  -v "$(pwd)/localrouter-home:/home/app" \
  -p 3625:3625 \
  -e DISPLAY="$DISPLAY" \
  --device /dev/dri \
  --group-add "$VIDEO_GID" \
  --group-add "$RENDER_GID" \
  ghcr.io/localrouter/localrouter:latest
```

## File locations inside the container

- Config: `/home/app/.localrouter/settings.yaml`
- Secrets: `/home/app/.localrouter/secrets.json` (file-based; the container
  has no DBus / Secret Service, so `LOCALROUTER_KEYCHAIN=file` is set
  automatically)
- Logs: `/home/app/.localrouter/logs/`

If you bind-mount the host user's `~/.localrouter` directly, do it with
matching uid/gid:

```bash
docker run --rm -it \
  -u $(id -u):$(id -g) \
  -e HOME="$HOME" \
  -v "$HOME":"$HOME" \
  -v /tmp/.X11-unix:/tmp/.X11-unix \
  -p 3625:3625 \
  -e DISPLAY="$DISPLAY" \
  --device /dev/dri \
  ghcr.io/localrouter/localrouter:latest
```

## Building the desktop image

```bash
docker build -t local-router .

# Pin to a specific release (per-arch AppImage URLs; BuildKit picks the
# right one for the target platform via TARGETARCH):
docker build \
  --build-arg APPIMAGE_URL_AMD64=https://github.com/LocalRouter/LocalRouter/releases/download/v0.1.0/LocalRouter_0.1.0_amd64.AppImage \
  --build-arg APPIMAGE_URL_ARM64=https://github.com/LocalRouter/LocalRouter/releases/download/v0.1.0/LocalRouter_0.1.0_aarch64.AppImage \
  -t local-router:0.1.0 .
```

## Troubleshooting

**`Authorization required, but no authorization protocol specified`**: re-run
`xhost +SI:localuser:$(whoami)` on the host before `docker run`.

**`MESA-LOADER: failed to open ...`**: add the GPU groups (see "GPU access")
or run without `--device /dev/dri` to fall back to software rendering.

**`Failed to bind to 0.0.0.0:3625`**: another process on the host is using
the port. Map a different host port: `-p 13625:3625`.

**Tray icon missing / minimized to tray**: most desktop environments don't
proxy tray icons through X11 forwarding. The window itself still works; use
the window controls instead of the tray menu.

## Note on package visibility

The first push to `ghcr.io/localrouter/localrouter` creates a private package
by default. After the first successful release build, an org admin needs to
mark the package public from the GitHub Packages UI (Settings → Packages →
Package settings → Change visibility → Public). Once public, subsequent
versions inherit that setting automatically.

## Limitations

- The desktop image runs on Linux hosts only (X11 forwarding requirement).
- linux/arm64 (Raspberry Pi 4/5 and other aarch64 hosts) is available for
  desktop images from v0.0.125 onward.

See [issue #5](https://github.com/LocalRouter/LocalRouter/issues/5) for the
original community proposal that this image is based on.
