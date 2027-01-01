# Password managers as built-in MCP servers

Status: phases 1 to 5 are done. Phase 6 is for later.

## Goal

Sign in to a password manager in LocalRouter and it becomes an MCP server that
clients can be given access to. The model never sees a password: it gets a
reference from the existing redaction. Every password that was fetched once is
redacted in all later traffic, permanently.

## What exists, and what is missing

| Needed | Today |
| --- | --- |
| References instead of secrets | `Vault` in `lr-secret-scanner/src/placeholders.rs`: `<localrouter-redacted id='…'/>`, per client, originals in the OS credential store, 14 days of inactivity |
| Restoring them | In LLM responses (gateway, HTTPS proxy, streams) and in tool arguments when LocalRouter runs the tool for an LLM request |
| Redacting tool results | Only once they are in an LLM request. A client that uses LocalRouter for MCP alone gets originals, and so do the tool-call events in Monitor and the response index |
| "Always redact this secret" | A salted PBKDF2 hash per client. It is compared only with values the scanner already found, so an ordinary password without a label near it is never recognised |
| Built-in MCP servers | `VirtualMcpServer` (skills, memory, marketplace, coding agents) |

So two parts are new besides the password managers: recognising a known password
anywhere in a text from its hash alone, and redacting at the MCP boundary.

## Design

### 1. Permanent index of known secrets

New module `lr-secret-scanner/src/known.rs`, stored in `known-secrets.db`
(SQLite, as `lr-context` uses) in the config directory.

- A random 256-bit key is created once and kept in the OS credential store, never
  in the database.
- For each secret the database holds: HMAC-SHA256 of the value, its length, a
  24-bit keyed tag of its first 8 bytes, the password manager and item id it came
  from, and the dates it was added and last seen. No value, no preview.
- Without the key the database says nothing about a password, not even a weak one.
  A plain or only salted hash would not do that: short passwords can be guessed.
- Searching does not hash every part of a text. Every password is found by its first
  8 characters: one pass over the text keeps a rolling hash of the last 8, which
  takes one step per character, and looks it up in a bitmap of the tags. Only where
  that hits is the full HMAC calculated, for the lengths stored under that tag.
- Measured with a prototype on an M-series Mac, in one thread, while it was also
  compiling: 16 MB of source text against 5,000 passwords takes 36 ms, with 1,605
  full hashes instead of hundreds of millions. All 100 planted passwords were found
  and nothing else.
- A match gives the value from the text itself, so it goes through the existing
  `Vault` and gets an ordinary reference.
- It is part of the `Vault`, not of `SecretScanEngine`: that one only runs when
  scanning is on, and every place that puts in references goes through a vault. The
  gateway, HTTPS proxy, WebSockets and streams then all have it. Nested JSON, URL and
  base64 encodings use the decoding in `encoding.rs`.
- Where nothing could restore a reference (batches) or the credential store fails, the
  password is removed for good instead.
- It applies to every client, also where secret scanning is Off or Notify.
  "Not a secret" still makes an exception for one client. A known secret is not asked
  about or notified: what happens with it is already decided.
- Short values: 6 or 7 characters match only as a whole word. 5 or fewer, and the
  most common passwords (`password`, `12345678`), are redacted in the tool's answer
  but not searched for, or ordinary text would be full of references. Where they are
  from is noted, so that they are asked about too.
- A changed password is a new entry. The old one stays, as it may still be in use
  somewhere.
- If the key is lost, the index cannot be used. LocalRouter says so and fills a new
  one as passwords are fetched.

### 2. Redaction at the MCP boundary

- A password manager hands over `SecretField`s, a type without `Serialize`,
  `Display` or a revealing `Debug`. Only the redaction can turn one into text, so
  forgetting it does not compile.
- On every fetch, in this order: add it to the index, register it in the client's
  `Vault`, answer with the reference. If one of them fails, the answer is an error.
  This differs on purpose from scanning, which lets content through on failure.
- This happens before Monitor, MCP logs, the response index and compression.
- `/mcp` requests get the client's `SecretContext`, as LLM requests have now.
  References in the arguments of any tool are restored before the tool runs, and
  results are redacted again.

### 3. Where a password is revealed

    password manager → LocalRouter → client → LocalRouter → model
                       (redacts)     has the reference      sees the reference

    model: write_file("….env", "TOKEN=<reference>") → LocalRouter → client writes the file
                                                      (restores)

The MCP server always answers with the reference. The original is put back only when
the model's own answer uses that reference, such as in a file to write, a command, or
the arguments of another MCP tool. This is what the existing redaction does for
detected secrets, and it stays the same.

- A client that uses LocalRouter for its model and for MCP needs nothing else.
- For a client that uses LocalRouter only for MCP, LocalRouter does not see the
  model's answer. References then work in the arguments of MCP tools, not in files or
  commands. Setup says so.
- Option "Ask before a password is used", off by default: an approval for each client
  and item, once, for an hour or until LocalRouter restarts ("always" is turning the
  option off). One-time codes are not asked about. It is for models that read untrusted
  content, which could tell them to send a reference to someone else.

### 4. The MCP servers

New crate `lr-passwords`, without Tauri:

```rust
trait PasswordManager {
    async fn status(&self) -> Status;             // not installed, signed out, locked, ready; account and server
    async fn sign_in(&self, step: SignInStep) -> Result<SignInStep>;
    async fn unlock(&self, method: Unlock) -> Result<()>;
    async fn lock(&self) -> Result<()>;
    async fn search(&self, query: &Query) -> Result<Vec<ItemSummary>>;   // never secrets
    async fn get(&self, id: &ItemId, fields: &[Field]) -> Result<Item>;  // SecretField
}
```

Each connection is a `VirtualMcpServer` named after it, for example
`bitwarden-personal`. The gateway adds and removes them while it runs, with
`tools/list_changed`.

| Tool | Answer |
| --- | --- |
| `status` | Locked or not, and which account on which server |
| `search` | Names, user names, web addresses, folders. No passwords, also no references |
| `get_item` | One item, secrets as references |
| `get_totp` | The current code as a reference, not added to the index: it expires |

Secrets are: passwords and old passwords, TOTP seeds, hidden fields, passkeys, SSH
and other private keys, card numbers and codes, ID numbers, and **the whole text of
notes**, since keys and passwords are often stored there. Attachments are listed by
name only.

Permissions are the usual ones per client and tool. New clients have no access; once
given, "Ask" allows `search` and asks for `get_item`, and "Allow" allows both.

Two more tools write, and ask each time, whatever their permission (only "Off"
counts). The approval shows the client, the item as the vault calls it, and where its
secrets come from. It can only be allowed once.

| Tool | Does | Where |
| --- | --- | --- |
| `create_item` | Adds a login or a note. Without a password, LocalRouter makes one, and the answer has a reference to it | Bitwarden, 1Password, Proton Pass |
| `update_item` | Changes what is given and nothing else | Bitwarden |

Both take the path of a file instead of notes: LocalRouter reads it, and its content
becomes the notes. The name, user name and address may not have a known password in
them, as they are shown.

A secret is given to a program only through its input, because other programs can
read arguments. That decides what can be written: `op` and `pass-cli` take changes
only as arguments, or lose the passkey of the item. `lpass` uploads in the background
and does not say if that failed, `keeper` has no way for values of several lines, and
a KeePass file may be written by another program at the same time.

### 5. Signing in and locking

- A page "Password managers" next to MCP servers: pick one, see whether its program
  is installed (and how to install it), sign in, unlock.
- It always shows the account and server, and says so if the manager's own app is on
  another account.
- Master passwords are typed into LocalRouter's window or the manager's own prompt,
  handed to the program through its environment or standard input, and never saved.
- When it locks is set for each connection, with Bitwarden's choices: immediately,
  after 1, 5, 15 or 30 minutes, 1 or 4 hours or a time of your own, when the computer is
  idle, when it sleeps, when the screen locks, **when LocalRouter restarts**, or
  **never**. Default: 15 minutes, screen lock, sleep.
- Until it locks, the session is only in memory, so a restart always locks it. Only
  "never" keeps the session key in the OS credential store to survive a restart.
- Managers whose own app decides, as 1Password's does, may ask again sooner. The page
  says so there.
- A tool call on a locked manager brings up the unlock prompt. With a remote server
  it appears in the connected UI; fingerprints only work on the server's machine.
- On phones the page is left out: they cannot start other programs.
- Bitwarden's app unlocks through `bw` itself: without `--nointeraction`, `bw unlock`
  asks the app first (2026.10). `bw` uses its sign-in of the terminal, or one of its own
  that LocalRouter keeps, which allows a second account.

LocalRouter does not bundle or download these programs.

### 6. Which ones, and why

**First, in this order** (decided). All have an official program that answers in JSON,
or an open file format.

| Manager | Through | Unlock | Phase |
| --- | --- | --- | --- |
| Bitwarden, self-hosted, Vaultwarden | `bw` | Touch ID through its app, master password | 2 |
| 1Password | `op` | Its app: fingerprint or password. Service account token without the app | 3 |
| KeePass, KeePassXC | The `.kdbx` file, read only, `keepass` crate (MIT) | Master password, key file | 3 |
| LastPass | `lpass show --json` | Master password, given on its standard input for each call | 4 |
| Proton Pass | `pass-cli … --output json` | Sign-in in the browser with a passcode for LocalRouter, or an access token | 4 |
| Keeper | Commander (MIT), `get --format json` | Master password; Touch ID too, once registered in Commander | 4 |

Notes on Keeper: Commander asks for codes and approvals only in a terminal, so the user
runs `keeper login` there once. It can be set to sign in without a password, so only its
shell, told to sign in anew, can check one. `--unmask` is needed for hidden fields.

Notes on Proton Pass: its own session lock ends after 15 minutes at most. Instead, the
key that encrypts the session comes from a passcode the user chooses, and LocalRouter
has it only while the vault is unlocked.

**Later:** the ones built into phones and browsers, then Dashlane (`dcli`, official).
One estimate gives Apple, Google and Microsoft about 55% of all users, but none has an
official way for another program to look up a password. Each has a live way that is not
official, and a transfer that is, but is a copy.

| Manager | Live | Transfer |
| --- | --- | --- |
| Google Password Manager (Chrome) | Mac and Linux: Chrome's own file, with its key from the keychain, which the system asks you about. Not on Windows, where Chrome locks the file to itself | Export file from Chrome; on Android the official credential transfer |
| Apple Passwords | Mac: through Apple's own extension in a supported browser, paired with a 6-digit code. Experimental | Export file from Passwords; on macOS 26 and later the official transfer between apps |
| Edge, Brave | As Chrome, the same file format | Export file |
| Firefox | Its own file, with the primary password if there is one | Export file |

**Only if someone asks:** NordPass, pass and gopass, RoboForm, Enpass. Few people use
them or their interfaces are unclear. Secret stores of servers, such as HashiCorp Vault
and Doppler, are another feature.

**Apple, in detail**

- Apple's helper program answers its browser extension. It lists logins for a web
  address and gives a password after Touch ID. Since macOS 15.4 the system only lets
  browsers on Apple's list start it, so LocalRouter cannot talk to it directly.
- The open-source `apw` (GPL-3.0, active, used on macOS 27) gets there by running such
  a browser in the background with Apple's extension in it. LocalRouter would do the
  same with a browser that is already installed and a profile of its own.
- Its limits: it looks up by web address, there is no search over everything; the code
  has to be typed again after each restart; an update of macOS or the browser can break
  it. The connection to the background browser must be a pipe, not an open port, or
  other programs could use it.
- The official transfer (`ASCredentialImportManager`) goes from Passwords to LocalRouter
  without a file. It needs a password extension in our app with Apple's entitlement. A
  signed release is there already. Not tried yet on a Mac.

**Google, in detail**

- Chrome keeps the synced passwords in its profile, encrypted with a key that is in the
  login keychain ("Chrome Safe Storage"). Reading it is local, always current and
  covers every password in that profile.
- Programs that steal passwords do the same, so a virus scanner may complain, and
  Google may close it as it did on Windows. LocalRouter only does it after the user
  turned it on for a profile, and only reads.
- Chrome has no lock of its own there, so LocalRouter's lock is the only one.

**Transferred passwords** are copies. They go into an encrypted KeePass file that
LocalRouter keeps, with its key in the OS credential store and the same locking. The
page shows how old the copy is and replaces it with the next transfer. An export file
is unencrypted: LocalRouter offers to delete it right after reading it.

## Phases

Each one can be released by itself.

1. **Index.** Key, database, search, hook into the scan engine, its page under Secret
   Scanning: number of entries by origin, remove one, remove all. "Always redact this
   secret" uses it too, which fixes that it misses values the rules do not find.
   Existing entries stay valid as they are.
2. **Bitwarden**, with everything the others need: the crate, redaction at the MCP
   boundary, restoring for `/mcp`, the page, setup, locking. It replaces the Bitwarden
   MCP server that is set up by hand.
3. **1Password and KeePass.**
4. **LastPass, Proton Pass and Keeper.**
5. **Writing.** Create an item with a password LocalRouter generates, so that the
   model never has it; store a file's content as a secret by its path; update.
   Always asks.
6. **Later: Google and Apple**, then Edge, Brave, Firefox and Dashlane. First a test of
   both live ways on a real Mac; what does not hold up comes as transfer only. The
   KeePass file for transferred passwords is part of this.

Every new command also gets its TypeScript types, demo mock and grant: a remote
caller needs `Manage` to connect a manager and never gets a password over the
control API.

## Tests

- No test password may appear in tool results, Monitor, logs, the response index,
  the database, or the request the model gets. One end-to-end test checks all of them
  for every manager, against programs that stand in for the real ones.
- Index: every position, overlapping values, all encodings, chunk borders in
  streams, short and common values, a lost key, 5,000 entries on 16 MB.
- The same password is redacted in a later conversation, by another client, after a
  restart, and with scanning off.
- Restoring: in files, commands and MCP arguments, a reference of another client, and
  with asking on: denied, allowed once.
- Locking: time, screen lock, sleep, restart, never, two clients at once, the program crashes, the
  account was changed elsewhere.
- By hand with a real account for each manager before it is called supported. Still
  open for 1Password, LastPass, Proton Pass and Keeper, and the docs say so.

## Limits to state in the docs

- Only traffic through LocalRouter is covered. A client that talks to its model
  directly, with MCP alone through LocalRouter, still gets references from the
  password tools, but what it reads elsewhere is not checked.
- Once restored for a local command, the password is on that machine. If the command
  prints it, the next request is redacted.
- Parts of a password, or a changed form (reversed, split over two messages), are not
  recognised.
- A client needs the same LocalRouter identity for MCP and for its LLM traffic, or
  its references cannot be restored. Setup checks this.

- An email address, a phone number or up to three plain words in notes or hidden
  fields are replaced in the answer, but not redacted elsewhere. Passwords always are.

## What the security review after phase 5 changed

- "Ask before a password is used" keeps working for entries removed from the index, for
  longer values that contain a password, and refuses when the key of the index is gone.
- The Monitor shows arguments as the client sent them, with references, and never the
  `password` and `notes` of a write.
- Notifications and requests that MCP servers send by themselves are masked too.
- Approvals show only the id and the name the vault has for it. Names with hidden
  characters are refused, and the source of the secrets comes first.
- A `{REF:…}` to a password in a public KeePass field stays a reference.
- A write that failed halfway says so and gives the reference to the new password.
- A file that cannot be used gives one answer, whatever is wrong with it.
- Locking during a renewed sign-in of LastPass or Proton Pass wins.

## Decisions

What is not marked as decided is a recommendation, and what the plan assumes.

1. Decided: a reference is restored when the model's answer uses it, without asking.
   Asking is an option.
2. The index covers every client, also those with secret scanning off.
3. Only fetched passwords are added. An option "Protect the whole vault" adds all
   of them right after unlocking; off by default.
4. Read only first, writing in phase 5.
5. Decided: locking as in Bitwarden, with "when LocalRouter restarts" and "never".

## Steps for the work itself

First: a todo list for the phase. Last, for each phase: review against this plan,
review test coverage, hunt for bugs with fresh eyes, then commit and push.
