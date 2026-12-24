# LocalRouter on Android and iOS

**Date**: 2026-12-24. Builds on [2026-12-22-SERVER_UI_SPLIT.md](2026-12-22-SERVER_UI_SPLIT.md).

## Goal

One app per phone with the two modes of the desktop app, chosen in the same
switcher at the top:

- **Built-in server**: the whole server (`lr-core`) runs on the phone. Other
  apps on it use `http://127.0.0.1:3625`.
- **Remote server**: control a LocalRouter elsewhere through the control API,
  with the same address, token and certificate fingerprint as on the desktop.

## Decisions

1. **Tauri mobile with the existing React UI and Rust core**, not a second
   app: `Backend` (switching, pinned certificates, event stream) and every view
   are shared, so the phone gets each feature as it is built.
2. **A crate of its own, `src-mobile/`**, with the bundle settings and the
   native projects. It is a thin library around `localrouter::mobile`. The
   desktop crate stays as it is: no `cdylib` to link in each build.
3. **What needs a desktop is left out** with `cfg(desktop)`: tray, popups,
   updater, start at login, background service, single instance.
4. **Approvals** are answered in the page, as in the browser UI.
5. **Android keeps the gateway up with a foreground service** and its
   notification, which is the system's rule for work without a window. It runs
   while the built-in server does and has a Stop action.
6. **iOS has no such mode.** There the built-in server serves while the app is
   open, and the app says so. Remote control is unaffected.
7. **Credentials**: on Android a file in the app's private folder, which no
   other app can read and which is excluded from backups; on iOS the keychain.
8. **The home folder is the app's data folder** (`HOME`), so every path of the
   server lands inside the sandbox.
9. **Certificates on Android**: OpenSSL is built in and finds the system's
   roots through a bundle written at start (`SSL_CERT_FILE`).

## What a phone cannot do

It cannot start other programs, so these are not offered for a server that
runs on a phone: STDIO MCP servers, coding agents, local model engines, skill
scripts, and configuring desktop tools. They are available when the phone
controls a server on a computer.

## Steps

0. Save this plan; track the steps.
1. `lr-core` compiles for `aarch64-linux-android` and `aarch64-apple-ios`.
2. `localrouter` library: desktop parts behind `cfg(desktop)`, `mobile::run`.
3. `src-mobile`: Tauri configuration, Android and iOS projects, icons.
4. Android: foreground service, notification permission, back button.
5. UI at phone width: navigation, headers, dialogs, two-pane views, tables.
6. UI for a server on a phone: hide what it cannot do.
7. Run on an Android phone: built-in server, a request from another app,
   remote control of a computer, leaving and returning to the app.
8. Run in the iOS simulator.
9. Docs: `docs/MOBILE.md`, AGENTS.md, README.md.

## Final steps

1. **Plan review**: compare with the implementation.
2. **Test coverage review**: unit tests for platform rules, e2e at phone width.
3. **Bug hunt**: re-read with fresh eyes: lifecycle, races, leftovers.
4. **Commit and push**: merge with `--no-ff`, push, watch the website deploy.
