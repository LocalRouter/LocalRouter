# Running localrouterd as a service

The desktop app installs a service for its own computer: **Settings → Servers →
Install as background service**. These examples are for machines without the
app.

Both examples expect the unpacked release archive in `/opt/localrouterd`. Keep
the `ui` folder next to the program; it is the browser UI.

```bash
sudo mkdir -p /opt/localrouterd
sudo tar -xzf localrouterd-*.tar.gz -C /opt/localrouterd --strip-components=1
```

Only one LocalRouter can use a configuration folder (`~/.localrouter`) at a
time. Quit the desktop app before starting the service for the same user.

## Linux (systemd)

```bash
mkdir -p ~/.config/systemd/user
cp /opt/localrouterd/service/localrouterd.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now localrouterd
loginctl enable-linger            # keep it running without a login session
journalctl --user -u localrouterd # address, certificate fingerprint, errors
```

The comments at the end of the unit file describe a system service.

## macOS (launchd)

```bash
sed "s|HOME_FOLDER|$HOME|" \
  /opt/localrouterd/service/ai.localrouter.localrouterd.plist \
  > ~/Library/LaunchAgents/ai.localrouter.localrouterd.plist
launchctl bootstrap gui/$(id -u) \
  ~/Library/LaunchAgents/ai.localrouter.localrouterd.plist
tail -f ~/Library/Logs/localrouterd.log
```

Stop and remove it with
`launchctl bootout gui/$(id -u)/ai.localrouter.localrouterd`.

If macOS asks whether `localrouterd` may use a keychain item, the API keys were
saved by the desktop app. Choose "Always Allow".

## Next steps

Create an access token for each app that connects:

```bash
/opt/localrouterd/localrouterd token create laptop
```

See [REMOTE_SERVER.md](https://github.com/LocalRouter/LocalRouter/blob/master/docs/REMOTE_SERVER.md)
for connecting, permissions and security.
