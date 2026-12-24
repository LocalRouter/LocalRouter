# Running LocalRouter as a separate server

The desktop app contains a LocalRouter server and its user interface (UI). You
can also run the server by itself, without a window, and control it from the
desktop app or from a browser. The server can run on the same machine or on
another one.

There are two ways to get a server that others can control:

- **`localrouterd`**, a program without a UI. Use it on a machine without a
  display or in a container. To keep the server of your own computer running
  without the app, use the app's [background service](#background-service).
- **A desktop app with remote control turned on.** Use it to control the
  LocalRouter on your workstation from another machine.

A server has two addresses:

| Address | Default | Used by |
| ------- | ------- | ------- |
| Gateway | `http://127.0.0.1:3625` | Apps that use models and MCP. This is the same with and without `localrouterd`. |
| Control address | `https://127.0.0.1:3627` | The desktop app or a browser that controls the server. |

## Install localrouterd

Every [release](https://github.com/LocalRouter/LocalRouter/releases) has these
archives:

| Platform | File |
| -------- | ---- |
| Linux | `localrouterd-<version>-linux-x64.tar.gz`, `-linux-arm64.tar.gz` |
| macOS | `localrouterd-<version>-macos-arm64.tar.gz` (Apple Silicon), `-macos-x64.tar.gz` (Intel) |
| Windows | `localrouterd-<version>-windows-x64.zip` |

The names without the version, such as `localrouterd-linux-x64.tar.gz`, always
download the latest release:

```bash
curl -fLO https://github.com/LocalRouter/LocalRouter/releases/latest/download/localrouterd-linux-x64.tar.gz
sudo mkdir -p /opt/localrouterd
sudo tar -xzf localrouterd-linux-x64.tar.gz -C /opt/localrouterd --strip-components=1
/opt/localrouterd/localrouterd
```

An archive contains the program, the browser UI in `ui/`, and service examples
in `service/`. Keep `ui/` next to the program. The release page shows the
SHA-256 of every file.

Requirements: Linux needs glibc 2.35 and OpenSSL 3 or later (Ubuntu 22.04,
Debian 12). Windows needs the Microsoft Visual C++ Redistributable.

Other ways to run it:

- **Docker**: see [DOCKER.md](DOCKER.md).
- **As a service**: [packaging/service](../packaging/service/README.md) has a
  systemd unit and a launchd plist. On Windows, create a Task Scheduler task
  that starts `localrouterd.exe` when you log on.
- **Nix**: `nix run github:LocalRouter/LocalRouter#localrouterd`.

`localrouterd` does not update itself. Install a newer archive or image, and
keep the desktop app and the server on the same version.

### Options

| Option | Environment variable | Meaning |
| ------ | -------------------- | ------- |
| `--control-host <IP>` | `LOCALROUTER_CONTROL_HOST` | Control address. `0.0.0.0` lets other machines connect. |
| `--control-port <PORT>` | `LOCALROUTER_CONTROL_PORT` | Control port. |
| `--control-tls <off\|self-signed>` | `LOCALROUTER_CONTROL_TLS` | Encryption. `off` works only with a loopback address. |
| `--ui-dir <DIR>` | `LOCALROUTER_UI_DIR` | Folder with the browser UI. |

Without these options the server uses its saved settings. An option overrides
the setting, and the UI then cannot change it.

`localrouterd info` shows the address and the certificate fingerprint of the
running server. Its log goes to standard error.

## Create an access token

A UI on another machine needs an access token. On the server's machine, as the
user that runs the server:

```bash
localrouterd token create laptop            # everything allowed
localrouterd token create phone --grant monitor
localrouterd token list
localrouterd token revoke laptop
```

The token is shown once, and the server keeps only a hash of it. Create one
token for each app or browser, so that you can revoke them separately. A
running server accepts and drops tokens at once, without a restart.

In the UI, tokens are under **Settings → Servers → Remote control → Access
tokens**. **Create token** offers **Full control**, **Read-only** (`read` and
`monitor`) and **Custom**.

### What a token allows

| Grant | Allows |
| ----- | ------ |
| `read` | See settings and status, without credentials or traffic. Every token has it. |
| `monitor` | See recorded traffic, logs, metrics and usage. |
| `configuration` | Change clients, routing, MCP servers, skills and settings. |
| `providers` | Change providers, their credentials and models. Credentials can be written, not read, so changing where a stored key is sent also needs `secrets`. Choosing the program of a local engine needs `manage`. |
| `intercept` | Answer approval requests. |
| `manage` | Run programs on the server's machine, change the machine, and manage remote control. Adding or enabling MCP servers, skills and coding agents, installing local engines, and setting up a client's proxy need it. |
| `secrets` | Reveal API keys and other credentials in plain text. |

Try It Out needs `configuration` and `secrets`, because it uses the gateway
with a client's key. Its direct mode, which uses no client, also needs
`manage`: it may use every MCP server, skill and coding agent.

`configuration` with `secrets` can act as any client, including one that may
use coding agents.

## Let other machines connect

By default the control address accepts connections from its own machine only.

- **`localrouterd`**: start it with `--control-host 0.0.0.0`, or set
  `LOCALROUTER_CONTROL_HOST=0.0.0.0` for the service. A specific address of the
  machine, such as `192.168.1.20`, limits it to that network.
- **Desktop app**: open **Settings → Servers**. Under **Remote control**, turn
  on the switch, select the network interfaces to use, and choose **Save**.
  Then create a token there.

With [Tailscale](https://tailscale.com), use its address only: select
**Tailscale**, or start `localrouterd` with the address that `tailscale ip -4`
shows. Then only devices in your tailnet can connect, wherever they are. If
Tailscale is not connected when the server starts, the address works as soon as
it is.

Open port 3627 in the machine's firewall if it has one.

This does not change the gateway. To let apps on other machines use models,
select the gateway's address under **Settings → General → Network Settings**.

## Connect from the desktop app

1. Open **Settings → Servers** and choose **Add server**, or choose
   **LocalRouter** at the top of the sidebar, then **Add server…**.
2. Enter the address, for example `https://192.168.1.20:3627`, and the access
   token. Choose **Test connection**.
3. The app shows the SHA-256 fingerprint of the server's certificate. Compare
   it with the one that the server shows: in its log, with `localrouterd info`,
   or under **Settings → Servers → Remote control**. If they are the same,
   choose **They match, continue**. The app does not send the token before
   this.
4. Choose **Add server**, then **Switch**.

The top of the sidebar shows **LocalRouter** and the server that the app
controls. Open it to switch to another server. Once you have added a server, you
can also switch in the tray menu. The app starts with the server it used last.

The app controls one server at a time. While it controls another server, its
built-in server does not run, and apps that use this machine's gateway cannot
reach it. The app asks before it stops the built-in server.

If the app later reports a different certificate, the certificate was replaced
on the server, or something is intercepting the connection. Compare the
fingerprint again before you continue.

## Connect from a browser

Open the control address, for example `https://192.168.1.20:3627`. The browser
warns about the self-signed certificate. Before you continue, open the
certificate in the browser and compare its SHA-256 fingerprint with the
server's. Then enter an access token.

The browser forgets the token when you close the tab, unless you select **Keep
me signed in on this browser**. **Sign out** in the server menu removes it from
the browser. It does not revoke the token.

On the server's own machine `http://127.0.0.1:3627` also works, without the
warning.

A desktop app with remote control turned on serves the browser UI too.

## Background service

The desktop app can move this computer's server into a background service. The
gateway then starts when you log in and keeps running when you quit the app.

Open **Settings → Servers** and choose **Install as background service**. The
app stops its built-in server, starts the service and controls it from then
on. Apps keep working, because the gateway address, the settings and the keys
stay the same. **Remove service** moves the server back into the app.
Switching to the built-in server offers the same, because only one of the two
can run. After you remove the service, the app always uses its built-in server.

The service is the app's own program, started with `--server`:

| | macOS | Linux | Windows |
| --- | --- | --- | --- |
| Registered as | launchd agent `ai.localrouter.server` | systemd user unit `localrouter-server.service` | `LocalRouter Server` in the registry's `Run` key |
| After a crash | restarts | restarts | starts with the app, or when you log in |

- It runs while you are logged in. On Linux, `loginctl enable-linger` keeps it
  running without a login session.
- After an update of the app it restarts with the new version, once no request
  is in progress.
- Its log is `~/.localrouter/logs/server.log`.
- The control address is always on, by default for this computer only.
- Remove the service before you uninstall the app.

The Flatpak, Snap, Docker and Nix packages cannot install it, and neither can
a Linux system without systemd. There, run `localrouterd` yourself.

**API keys on Linux.** The desktop app saves API keys in the kernel's keyring,
which is emptied when the machine restarts. Installing the service copies them
to `~/.localrouter/secrets.json`, which only your user can read. The app uses
that file from then on, also after you remove the service.

### localrouterd on the same machine

You can also run `localrouterd` yourself, for example as a
[service](../packaging/service/README.md) for a user without the desktop app.
Only one server can use a configuration folder (`~/.localrouter`) at a time, so
quit the desktop app before you start it. The app then reports that its
built-in server did not start. In the menu at the top of the sidebar, choose **Connect to the
server running on this computer**. This needs no token and no fingerprint
check: the app reads both from a file that only your user can read.

To go back, stop `localrouterd` first, then switch to the built-in server.

On macOS the system can ask once per API key whether `localrouterd` may use
it. The question appears on the screen of the server's Mac.

To run a second, independent server, set `LOCALROUTER_ENV=<name>`. It then uses
`~/.localrouter-<name>`. Give it other gateway and control ports, and add it to
the desktop app with its address and a token.

## Differences when the server is on another machine

- **Files and programs** are those of the server's machine. File dialogs show
  its folders. MCP servers, skills, coding agents and local models run there.
- **Try It Out** works through the control connection. The gateway does not
  need to accept connections from your machine.
- **How to connect** instructions show the address of the server's gateway. It
  must accept connections from the machine where you use them.
- **Signing in to a provider or MCP server** happens in the browser on your
  machine. The desktop app receives the browser's answer and passes it to the
  server. If the browser shows an error page after you sign in, or if you use
  the browser UI, copy the address of that page into the field below the
  sign-in and choose **Continue**.
- **Approval requests** appear in every connected UI. The first answer counts.

## Security

- **A token with every grant can run programs on the server's machine** as the
  user that runs the server, and can read all stored credentials. Treat it like
  a password, and give a UI that only watches a read-only token.
- Connections from other machines are always encrypted. Plain HTTP works only
  within the server's own machine.
- The certificate is made by the server and stays the same. It is safe only if
  you compare the fingerprint when you first connect.
- The control address is separate from the gateway. Keys of gateway clients do
  not work there, and access tokens do not work on the gateway.
- Do not expose the control address to the internet. Use a VPN or an SSH
  tunnel, which also works while the server listens on `127.0.0.1` only:

  ```bash
  ssh -N -L 13627:127.0.0.1:3627 user@server
  ```

  Then connect to `http://127.0.0.1:13627` with a token. SSH encrypts the
  connection.
- Run the server as a user of its own if it should not be able to use your
  files.
- To revoke access, revoke the token. Connected UIs that use it are
  disconnected.
- LocalRouter sends no telemetry, and it does not search the network for
  servers. The app connects only to the addresses you add.

## Troubleshooting

**"Another LocalRouter is already running with this configuration folder"**:
quit the desktop app or stop the service that uses it.

**The background service does not start**: the app shows the reason, and
`~/.localrouter/logs/server.log` has more. Port 3627 must be free.

**The app rejects an `http://` address**: only addresses of the same machine
can be used without encryption. Use `https://`.

**"The access token is not valid"**: it was revoked, or it belongs to another
server. Create a new one.

**The connection times out**: the server listens on `127.0.0.1` only, or a
firewall blocks port 3627. `localrouterd info` on the server shows whether it
runs.

**The browser shows "This is the control address of a LocalRouter server"**:
the browser UI is not installed. Put the archive's `ui` folder next to the
program, or set `LOCALROUTER_UI_DIR`.
