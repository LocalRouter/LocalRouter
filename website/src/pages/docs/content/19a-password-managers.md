<!-- @entry password-managers-overview -->

Connect a password manager to LocalRouter, and the clients you choose can find and use its passwords without seeing them. It becomes a built-in MCP server. Where an item has a password, its answer has a reference such as `<localrouter-redacted id='…'/>` instead. LocalRouter puts the password in where the reference is used.

Every password that was read once is recognised from then on and redacted in the requests of every client, also in later conversations and after a restart. See [Always redacted](/docs/secret-scanning).

| Password manager | Through | Unlocked with |
| --- | --- | --- |
| Bitwarden, self-hosted Bitwarden, Vaultwarden | `bw`, the official command line program | Touch ID, Windows Hello or the Bitwarden app; master password |
| 1Password | `op`, the official command line program | The 1Password app; service account token |
| KeePass, KeePassXC and other apps with `.kdbx` files | `keepassxc-cli`, the official command line program of KeePassXC | Master password, with a key file if there is one |
| LastPass, on macOS and Linux | `lpass`, the official command line program | Master password |
| Proton Pass | `pass-cli`, the official command line program | A passcode you choose; personal access token |
| Keeper | `keeper`, the official command line program | Master password |

<!-- @entry password-managers-setup -->

Open **MCPs → Passwords** and choose **Connect**. Then sign in or unlock it. From the app on a phone this works too, when it is connected to the LocalRouter on your computer.

LocalRouter does not contain the programs. If one is missing, the page shows the command that installs it, for example with Homebrew or WinGet. **Install** runs it on the machine of LocalRouter and shows its output. Commands that need `sudo` are only shown for copying. For 1Password on Linux, follow its own instructions.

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

- `keepassxc-cli` is part of KeePassXC. It also opens files of KeePass and other apps, which do not need to be installed.
- Enter the path of the file on the machine LocalRouter runs on. Changes that KeePass, KeePassXC or a sync program write to it are read right away.
- A key file is supported together with a master password. Files that open with only a key file, a YubiKey or a Windows account are not.
- With **never**, LocalRouter keeps the master password in the credential store of the system.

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

Which clients may use it is set where it is for every other MCP server: under **MCP** in the settings of the client. Set **Allow**, **Ask** or **Off** for the password manager or for each tool. A client that may use all MCP servers may use this one too. The names of the tools start with the name you gave it.

| Tool | Answer |
| --- | --- |
| `status` | Whether it is locked, and which account it is |
| `search` | Names, user names, web addresses and folders of items |
| `get_item` | One item, with references in place of its secrets |
| `get_totp` | The current one-time code, as a reference |
| `create_item` | The new login or note, with references in place of its secrets |
| `update_item` | What was changed, with references in place of its secrets |
| `delete_item` | That the item was deleted |

Secrets are passwords and earlier passwords, one-time code keys, hidden fields, private keys, card numbers and codes, ID numbers, and the whole text of notes. Attachments are listed by name only.

<!-- @entry password-managers-writing -->

A client can add items, for example an account it just created for you or a key file it made. With **Ask**, the prompt shows which client it is, what the item is called, its user name and address, and where its secrets come from, and you allow it once.

| Password manager | Add items | Change items | Delete items |
| --- | --- | --- | --- |
| Bitwarden, Vaultwarden | Yes | Yes | Yes, to the trash for 30 days |
| 1Password | Yes | No: changing an item through `op` can delete its passkey | Yes, to Recently Deleted for 30 days |
| Proton Pass | Yes | No: `pass-cli` takes new values only in a way other programs can read | Yes, for good |
| KeePass, LastPass, Keeper | No | No | No |

- If the client gives no password for a login, LocalRouter makes a random one of 24 characters. The client gets a reference to it, and can use it like any other, for example in a configuration file.
- A reference to one password can be used for another item, so a password can be copied without the client seeing it.
- The client can give the path of a file, such as a private key. LocalRouter reads it and stores its content in the notes, without showing it to the client. The path is on the machine LocalRouter runs on, and a file can have up to 64 KB. Files that are not text are stored as base64. Bitwarden takes about 7 KB in the notes.
- Everything that was written is always redacted from then on.
- When an item is changed, what the client does not mention stays as it is. Bitwarden keeps the previous password in the history of the item.
- New items go to your personal vault in Bitwarden, the default vault in 1Password, or the first vault in Proton Pass or of a service account.
- If the password manager fails while it saves an item, the client is told that the item may be there all the same, and gets the reference to the password that was made for it.

<!-- @entry password-managers-use -->

A reference is replaced with its password when the answer of the model uses it, for example in a file it writes or a command it runs, and in the arguments of a tool of another MCP server. The model and its provider do not get the password.

- A reference works in every client that may read items of that password manager, whichever client got it, and in clients that do not use MCP through LocalRouter. An app whose tools and whose model are two clients in LocalRouter, such as Claude Code, can so use a password from its tools in files and commands.
- If the model of an app does not go through LocalRouter at all, LocalRouter does not see what it writes. References then work in the arguments of MCP tools, but not in files or commands.
- **Ask before a password is used** is off by default. When it is on, you see the item and where its password goes before it is put in, and can allow it once, for an hour or until LocalRouter restarts. It is useful for models that read content of others, which could tell them to send a reference somewhere. If you deny it, the reference stays. One-time codes are not asked about. If LocalRouter cannot tell whose password it is, because the key of the list of known secrets is gone from the credential store of the system, the reference stays.
- **Redact every password of this vault** also recognises passwords that no client has read, for example when one is in a file the model sees.

<!-- @entry password-managers-locking -->

Choose when the vault locks: immediately after each use, after a time without use, **only when LocalRouter restarts**, or **never**. It can also lock when the screen is locked, when the computer sleeps or when nobody used it for five minutes. By default it locks after 15 minutes, with the screen, and when the computer sleeps.

Until it locks, the session is only in memory, so a restart locks it. Only with **never** is the session kept in the credential store of the system.

If a client needs an item while the vault is locked, LocalRouter asks you to unlock it. The prompt also appears in an app that is connected to this server from another device. There it needs the password, because a fingerprint is checked on the machine of the server.

<!-- @entry password-managers-limits -->

- LocalRouter uses password managers only through their official command line programs. Google Password Manager, Apple Passwords, Firefox and Enpass have none.
- 1Password, LastPass, Proton Pass and Keeper are new. They were tested with programs that answer as theirs do, not yet with real accounts.
- Only what goes through LocalRouter is redacted.
- Once a password is in a file or a command, it is on that machine. If the model reads the file or the output of the command, the password is redacted again.
- Parts of a password, or a changed form of it such as reversed text, are not recognised.
- Passwords of five or fewer characters, and very common ones such as `12345678`, are replaced in the answer of the tool but are not redacted elsewhere, because they occur in ordinary text. The same goes for notes and hidden fields that only have an email address, a phone number or up to three plain words.
- A server that runs on a phone has no password managers, because it cannot start other programs.
