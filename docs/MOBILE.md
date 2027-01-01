# LocalRouter on a phone

LocalRouter for Android and iOS is the same app as on a computer, with a layout
for a small screen. The switcher at the top chooses what it controls:

- **Built-in server**: LocalRouter runs on the phone. Other apps on the phone
  use `http://127.0.0.1:3625`, with a client key you create in the app.
- **Another server**: the phone controls the LocalRouter of a computer.

For Android, download
[LocalRouter_android.apk](https://github.com/LocalRouter/LocalRouter/releases/latest/download/LocalRouter_android.apk)
on the phone and open it. Android asks once whether your browser may install
apps. To update, install the package of a newer release the same way; settings
and servers stay. It needs Android 9 and a 64-bit ARM processor.

There is no store listing yet, and for iOS you have to [build the app](#build-it)
and install it by hand.

## Control a computer from the phone

1. On the computer, open **Settings → Servers** and turn on **Remote control**.
   Select the network interface through which the phone reaches it: the one of
   your home network, or **Tailscale** to connect from anywhere.
2. Create an access token there.
3. On the phone, tap the name at the top, then **Add server…**. Enter the
   address (for example `https://192.168.1.20:3625`) and the token.
4. Compare the certificate's fingerprint with the one the computer shows.

[Running LocalRouter as a separate server](REMOTE_SERVER.md) explains
addresses, tokens and certificates.

Approval requests of the server you control appear in the app. On iOS a
notification tells you about them while the app is in the background, as long as
the system keeps the app running. Android does better:

## Notifications (Android)

The phone stays connected to every server that is on, also while the app is
closed and after a restart of the phone.

- **Connected servers (always shown)**: a permanent notification for each server
  that is on. Android asks for it as long as the app keeps a connection. It says
  whether the server can be reached and how much of your subscriptions' limits is
  used, such as `Claude 45% · Codex 10%`, each at the limit it is closest to.
  Expand it for every limit and when it renews. Like the menu bar of the server, it
  shows what is left instead if you chose that there. The usage is at most about five
  minutes old, and new when you turn the screen on. Minimize this category
  in the system's settings if it is in the way; the others stay as they are.
- **Problems**: appears when a provider or MCP server is down, the gateway stopped
  or the server could not be reached, for a minute, or at once when it rejects
  the access token. It goes away by itself once that is solved. A problem that
  returns within an hour makes no sound.
- **Approvals**: each request is a notification of its own, with the main buttons
  of its dialog, such as **Deny Once** and **Allow Once**, and the icon and color
  of its type. So are notices, such as
  secrets found in a request that was already sent. Tap a notification to open the
  dialog, with everything else it offers: change the request, allow it always,
  look at a secret, fill in a form. Allowing needs the phone unlocked, and the
  lock screen does not show what the request is about. Before Android 12 the
  button that allows opens the dialog, and you allow the request there.

Swiping a notification away answers nothing. A request then waits in the app until
it is answered or expires. A problem stays away until something else breaks, or it
is solved and comes again. The permanent notification returns when you open the
app or switch servers.

The access token needs **Intercept** for approvals and **Monitor** for the usage.
Without them you only get the status.

Turn a server off with **Turn off** in its notification, or in the app under
**Settings → Servers**. The phone then no longer connects to it, and the switcher
leaves it out. For the built-in server it means that it does not run.

The connection sends something at least once a minute while nothing happens. If
notifications come late, allow unrestricted battery use for LocalRouter in the
system's settings.

## The server on the phone

| | Android | iOS |
| --- | --- | --- |
| Serves other apps | While it is on, also while the app is closed | Only while LocalRouter is open |
| Stop it | **Turn off** in its notification, or its switch in **Settings → Servers** | Close the app |
| Start it | The same switch | Open the app |
| Settings and credentials | In the app's private folder, left out of backups | Settings in the app's folder, credentials in the keychain |

A phone does not let an app start other programs. A server on a phone
therefore has no STDIO MCP servers, coding agents, local model engines or skill
scripts, and does not configure other apps. All of these work when the phone
controls a server on a computer.

The server keeps running while the app controls another one. On iOS its approval
requests wait until you switch back to it.

Android may still end the server to save power. If that happens, allow
unrestricted battery use for LocalRouter in the system's settings.

## Build it

The native projects are in `src-mobile/gen`. The app itself is
`src-tauri/src/mobile.rs`, and the frontend is the one in `src/`.

On Android it has three processes: the app, the built-in server
(`ServerService.kt`), and the one behind the notifications (`WatchService.kt`,
`src-tauri/src/watch.rs`).

```bash
npm ci
npm --prefix src-mobile ci
```

### Android

Needs JDK 17 or later, the Android SDK (platform 36) and the NDK, with
`ANDROID_HOME`, `NDK_HOME` and `JAVA_HOME` set, and Perl and Make, which build
OpenSSL.

```bash
rustup target add aarch64-linux-android
# The build of OpenSSL uses these tools of the NDK.
export PATH="$(ls -d "$NDK_HOME"/toolchains/llvm/prebuilt/*/bin):$PATH"
export RANLIB_aarch64_linux_android=llvm-ranlib
npm --prefix src-mobile run android:build
adb install -r src-mobile/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk
```

Without a key of its own, the package is signed with this computer's debug key.
To sign it with another one, create `src-mobile/gen/android/keystore.properties`,
which Git ignores:

```properties
storeFile=/path/to/release.jks
storePassword=…
keyAlias=…
keyPassword=…
```

Releases are signed in `.github/workflows/android.yml` with the key in the
repository secret `ANDROID_KEYSTORE` (a PKCS #12 keystore as base64, with the
key `localrouter`) and its password in `ANDROID_KEYSTORE_PASSWORD`. Keep a copy
of both: without them no installed app can be updated.

Android installs an update only if it has the same key as the installed app and
its version is not older. The version comes from the root `package.json`, which
a release updates.

### iOS

Needs Xcode and CocoaPods.

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
npm --prefix src-mobile run tauri -- ios build --target aarch64-sim --debug
```

A build for an iPhone also needs your team: set `APPLE_DEVELOPMENT_TEAM`.
