# LocalRouter on a phone

LocalRouter for Android and iOS is the same app as on a computer, with a layout
for a small screen. The switcher at the top chooses what it controls:

- **Built-in server**: LocalRouter runs on the phone. Other apps on the phone
  use `http://127.0.0.1:3625`, with a client key you create in the app.
- **Another server**: the phone controls the LocalRouter of a computer.

There is no store listing yet. [Build the app](#build-it) and install it by
hand.

## Control a computer from the phone

1. On the computer, open **Settings → Servers** and turn on **Remote control**.
   Select the network interface through which the phone reaches it: the one of
   your home network, or **Tailscale** to connect from anywhere.
2. Create an access token there.
3. On the phone, tap the name at the top, then **Add server…**. Enter the
   address (for example `https://192.168.1.20:3627`) and the token.
4. Compare the certificate's fingerprint with the one the computer shows.

[Running LocalRouter as a separate server](REMOTE_SERVER.md) explains
addresses, tokens and certificates.

Approval requests of the server you control appear in the app. While the app is
in the background, a notification tells you about them, as long as the system
keeps the app running.

## The server on the phone

| | Android | iOS |
| --- | --- | --- |
| Serves other apps | Until you stop it or restart the phone, also while the app is closed | Only while LocalRouter is open |
| Stop it | **Stop** in its notification | Close the app |
| Start it | Open the app; **Start** if you stopped it | Open the app |
| Settings and credentials | In the app's private folder, left out of backups | Settings in the app's folder, credentials in the keychain |

A phone does not let an app start other programs. A server on a phone
therefore has no STDIO MCP servers, coding agents, local model engines or skill
scripts, and does not configure other apps. All of these work when the phone
controls a server on a computer.

The server keeps running while the app controls another one, and starts again
with the app unless you stopped it. Its approval requests wait until you switch
back to it.

Android may still end the server to save power. If that happens, allow
unrestricted battery use for LocalRouter in the system's settings.

## Build it

The native projects are in `src-mobile/gen`. The app itself is
`src-tauri/src/mobile.rs`, and the frontend is the one in `src/`.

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
