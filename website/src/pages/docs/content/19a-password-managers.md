<!-- @entry password-managers-overview -->

Connect a password manager to LocalRouter, and the clients you choose can find and use its passwords without seeing them. It becomes a built-in MCP server. Where an item has a password, its answer has a reference such as `<localrouter-redacted id='…'/>` instead. LocalRouter puts the password in where the reference is used.

Every password that was read once is recognised from then on and redacted in the requests of every client, also in later conversations and after a restart. See [Always redacted](/docs/secret-scanning).

| Password manager | Through | Unlocked with |
| --- | --- | --- |
| Bitwarden, self-hosted Bitwarden, Vaultwarden | `bw`, the official command line program | Touch ID, Windows Hello or the Bitwarden app; master password |
| 1Password | `op`, the official command line program | The 1Password app; service account token |
| KeePass, KeePassXC and other apps with `.kdbx` files | The file itself, which LocalRouter only reads | Master password, with a key file if there is one |
| LastPass, on macOS and Linux | `lpass`, the official command line program | Master password |
| Proton Pass | `pass-cli`, the official command line program | A passcode you choose; personal access token |
| Keeper | `keeper`, the official command line program | Master password |

<!-- @entry password-managers-setup -->

Open **MCPs → Passwords** and choose **Connect**. If the program it needs is missing, the page says how to install it. LocalRouter neither contains nor downloads it. Then sign in or unlock it.

A password you type in to unlock a vault is not stored, unless the vault is set to lock **never** and cannot be opened again in another way. The page says so where that is the case.

**Bitwarden**

- By default LocalRouter uses the sign-in `bw` has in the terminal, and locking here locks it there too. With a sign-in of its own, `bw` in the terminal stays as it is, and a second account can be connected.
- For a server of your own, enter its address when signing in. Two-step codes from an authenticator app or email, and codes for a new device, are asked for. Accounts that sign in with a passkey, a security key or Duo use their API key.
- To unlock with a fingerprint, turn on **Unlock with Touch ID** (or Windows Hello) and **Allow browser integration** in the Bitwarden app. The app has to be open and signed in to the same account.

**1Password**

- In the 1Password app, turn on **Integrate with 1Password CLI** under **Settings → Developer**. The app then asks whether LocalRouter may read items, with a fingerprint or your account password, and asks again after 10 minutes without use.
- If the app has several accounts, enter the address or email of the one to use.
- For a machine without the app, or to offer only some vaults, choose **A service account**. LocalRouter asks for its token when it is unlocked.

**KeePass**

- Enter the path of the file on the machine LocalRouter runs on. Changes that KeePass, KeePassXC or a sync program write to it are read right away.
- A key file is supported together with a master password. Files that open with only a key file, a YubiKey or a Windows account are not.
- With **never**, LocalRouter keeps a hash of the master password in the credential store of the system. It is enough to open the file.

**LastPass**

- The sign-in is one of its own, so `lpass` in the terminal stays as it is. A code of your authenticator is asked for, or you agree to the sign-in on your phone. LastPass may first send an email to allow the new device.
- Accounts that sign in through a company are not supported by `lpass`, and there is no `lpass` for Windows.
- With **never**, LocalRouter keeps the master password in the credential store of the system.

**Proton Pass**

- You sign in on a page of Proton in the browser. Before that, you choose a passcode. It encrypts the sign-in on this machine and unlocks Proton Pass in LocalRouter. Proton does not know it. If you forget it, sign out and in again.
- To offer only some vaults, choose **A personal access token** and create one in Proton Pass. LocalRouter asks for it when it is unlocked.
- The program is part of paid Proton plans.
- Searches find items by name and folder only, because `pass-cli` lists nothing else.

**Keeper**

- First run `keeper login` in a terminal once. Keeper asks there for the approval of the device and for your two-step code. Let it remember the code for as long as possible.
- Keeper loads the whole vault for every call, so an answer takes some seconds.
- With **never**, LocalRouter keeps the master password in the credential store of the system. Signing out in LocalRouter leaves `keeper` in the terminal signed in.

<!-- @entry password-managers-clients -->

No client has access by itself, also not one that may use all MCP servers. Turn it on for each client, on the page of the password manager or under **MCP** in the settings of the client. The names of the tools start with the name you gave it.

| Tool | Answer |
| --- | --- |
| `status` | Whether it is locked, and which account it is |
| `search` | Names, user names, web addresses and folders of items |
| `get_item` | One item, with references in place of its secrets |
| `get_totp` | The current one-time code, as a reference |

With **Ask**, a client can search, and you are asked before an item is read.

Secrets are passwords and earlier passwords, one-time code keys, hidden fields, private keys, card numbers and codes, ID numbers, and the whole text of notes. Attachments are listed by name only. Clients can only read: nothing in the vault is changed.

<!-- @entry password-managers-use -->

A reference is replaced with its password when the answer of the model uses it, for example in a file it writes or a command it runs, and in the arguments of a tool of another MCP server. The model and its provider do not get the password.

- Each client has its own references. One client cannot use those of another.
- If a client uses LocalRouter only for MCP and not for its model, LocalRouter does not see what the model writes. References then work in the arguments of MCP tools, but not in files or commands. The page shows this next to such clients.
- **Ask before a password is used** is off by default. When it is on, you see the item and where its password goes before it is put in, and can allow it once, for an hour or until LocalRouter restarts. It is useful for models that read content of others, which could tell them to send a reference somewhere. If you deny it, the reference stays. One-time codes are not asked about.
- **Redact every password of this vault** also recognises passwords that no client has read, for example when one is in a file the model sees.

<!-- @entry password-managers-locking -->

Choose when the vault locks: immediately after each use, after a time without use, **only when LocalRouter restarts**, or **never**. It can also lock when the screen is locked, when the computer sleeps or when nobody used it for five minutes. By default it locks after 15 minutes, with the screen, and when the computer sleeps.

Until it locks, the session is only in memory, so a restart locks it. Only with **never** is the session kept in the credential store of the system.

If a client needs an item while the vault is locked, LocalRouter asks you to unlock it. The prompt also appears in an app that is connected to this server from another device. There it needs the password, because a fingerprint is checked on the machine of the server.

<!-- @entry password-managers-limits -->

- Only what goes through LocalRouter is redacted.
- Once a password is in a file or a command, it is on that machine. If the model reads the file or the output of the command, the password is redacted again.
- Parts of a password, or a changed form of it such as reversed text, are not recognised.
- Passwords of five or fewer characters, and very common ones such as `12345678`, are replaced in the answer of the tool but are not redacted elsewhere, because they occur in ordinary text.
- A server that runs on a phone has no password managers, because it cannot start other programs.
