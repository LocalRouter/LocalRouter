<!-- @entry yaml-config -->

LocalRouter uses a YAML configuration file as its primary configuration store. The config file defines providers (type and enabled status — keys are stored separately in the keychain), clients (name, strategy reference, permissions), strategies (model selection, rate limits), and MCP server configurations (transport, auth, tools).

The config is loaded on startup and watched for changes. Modifications through the UI are written back to the YAML file automatically.

<!-- @entry config-file-location -->

The configuration file is `settings.yaml` in the folder `.localrouter` of your home directory, on every operating system. The folder also holds the database, the logs and downloaded models, and is created on first launch.

<!-- @entry config-macos -->

`~/.localrouter/settings.yaml`

<!-- @entry config-linux -->

`~/.localrouter/settings.yaml`

<!-- @entry config-windows -->

`%USERPROFILE%\.localrouter\settings.yaml`

`%USERPROFILE%` is usually `C:\Users\<username>`.

<!-- @entry config-migration -->

When the config format changes between versions, LocalRouter automatically migrates your config on startup. The first time it saves the migrated config, it keeps the old file as `settings.yaml.v<version>` in the same folder. To go back to an earlier version, restore that file as `settings.yaml`.

If `settings.yaml` is damaged when LocalRouter starts, the newest usable backup (`settings.yaml.backup.*`) takes its place, and the damaged file is kept as `settings.yaml.unreadable-<time>`. Without a usable backup LocalRouter does not start its server and leaves the file as it is.

<!-- @entry environment-variables -->

Two environment variables change where LocalRouter keeps its data. They must be set for the LocalRouter process itself.

- `LOCALROUTER_ENV` — Use another folder: `LOCALROUTER_ENV=<name>` keeps everything in `~/.localrouter-<name>/`. Development builds use `~/.localrouter-dev/` without it.
- `LOCALROUTER_KEYCHAIN` — Set to `file` to store secrets in a plain text file instead of the OS keychain (development only, not recommended for production)

The port, the address, the log level and everything else are set in the app under **Settings**, or in `settings.yaml`.
