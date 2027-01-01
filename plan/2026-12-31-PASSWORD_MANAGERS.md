# Password managers as built-in MCP servers

Status: proposed, not started.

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
- It is one more finder in `SecretScanEngine`, next to the rules. The gateway,
  HTTPS proxy, WebSockets, streams and batches then all have it. Nested JSON, URL
  and base64 encodings use the decoding in `encoding.rs`.
- It applies to every client, also where secret scanning is Off or Notify.
  "Not a secret" still makes an exception for one client.
- Short values: 6 or 7 characters match only as a whole word. 5 or fewer, and the
  most common passwords (`password`, `12345678`), are redacted in the tool's answer
  but not added, or ordinary text would be full of references.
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
- **MCP servers that are not built in** answer LocalRouter with the plain password.
  With the switch "Contains passwords" on such a server, fields such as `password`,
  `totp`, `privateKey` and `notes` in its results are treated the same before they go
  on to the client. This protects a Bitwarden MCP server that is already set up,
  before phase 3.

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
- Option "Ask before a password is used", off by default: an approval for each item
  and tool, once, for the session or always. It is for models that read untrusted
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
`bitwarden_personal`. Virtual servers are only added at startup now; the gateway
learns to add and remove them while it runs, with `tools/list_changed`.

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
given, `search` is allowed and `get_item` asks.

The first version only reads. See phase 6 for writing.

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

LocalRouter does not bundle or download these programs.

### 6. Which ones, and why

The rule: it has an official program or an open file format that gives one item to
another program in a form that can be read reliably. Scraping an app's private
database is out: it breaks with updates and goes around the manager's own lock.

**Included**

| Manager | Why | Through | Unlock | Phase |
| --- | --- | --- | --- | --- |
| Bitwarden, self-hosted, Vaultwarden | Asked for; official program with JSON; works in our MCP fork | `bw` | Touch ID through the desktop app, master password | 3 |
| 1Password | Official program with JSON, unlocked by its app | `op` | Its app: fingerprint or password. Service account token without the app | 4 |
| KeePass, KeePassXC | Open file format, no other program needed | The `.kdbx` file, read only, `keepass` crate (MIT) | Master password, key file | 4 |
| Proton Pass | Official program with JSON, documented for agents | `pass-cli` | Sign-in in the browser | 5 |
| Dashlane | Official program with JSON | `dcli` | Touch ID on macOS, master password | 5 |
| LastPass | Widely used, official program. The last change to it I found is from April 2025, so last in line | `lpass` | Master password | 5 |
| pass, gopass | Open format, simple programs | `pass`, `gopass` | GPG key | 5 |

**Only if a test shows that it works**

| Manager | What is open | Phase |
| --- | --- | --- |
| NordPass | Has an official program (`np`), but I found no documented way to get one password in a readable form | 5 |
| Keeper | Official program (Commander) with JSON, but a sign-in without questions needs a registered device and ends after 30 days at most | 5 |

**Not included**

| Manager | Why |
| --- | --- |
| Apple Passwords | Apple gives an app only the passwords of its own websites, with an entitlement |
| Google Password Manager, Chrome | I found only the export to an unencrypted file |
| Enpass | I found no official program, only tools by others that read its database |
| RoboForm | I found no official documentation of a program or interface, and contradicting claims elsewhere |
| Firefox, Edge and other browsers | Not looked into. They keep passwords for themselves, like Chrome |

**Later, as a group of its own:** HashiCorp Vault, Doppler, Infisical and the secret
stores of AWS, Google Cloud and Azure. They fit technically, but hold secrets of
servers and have tokens and paths instead of sign-ins and items.

Anything left out can still be connected as an ordinary MCP server with "Contains
passwords" on, which gives it the same redaction.

## Phases

Each one can be released by itself.

1. **Index.** Key, database, search, benchmark, hook into the scan engine, its page
   under Secret Scanning: number of entries by origin, remove one, remove all.
   "Always redact this secret" uses it too, which fixes that it misses values the
   rules do not find. Existing entries stay valid as they are.
2. **MCP boundary.** `SecretContext` for `/mcp`, restoring and redacting, "Contains
   passwords" for other servers, the option to ask.
3. **Bitwarden**, with the crate, the gateway changes, the page, setup, locking.
4. **1Password and KeePass.**
5. **Proton Pass, Dashlane, pass and gopass, LastPass**, one at a time. Then test
   NordPass and Keeper, and add them if they pass.
6. **Writing.** Create an item with a password LocalRouter generates, so that the
   model never has it; store a file's content as a secret by its path; update.
   Always asks.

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
- By hand with a real account for each manager before it is called supported.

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

## Decisions

What is not marked as decided is a recommendation, and what the plan assumes.

1. Decided: a reference is restored when the model's answer uses it, without asking.
   Asking is an option.
2. The index covers every client, also those with secret scanning off.
3. Only fetched passwords are added. An option "Protect the whole vault" adds all
   of them right after unlocking; off by default.
4. Read only first, writing in phase 6.
5. Decided: locking as in Bitwarden, with "when LocalRouter restarts" and "never".

## Steps for the work itself

First: a todo list for the phase. Last, for each phase: review against this plan,
review test coverage, hunt for bugs with fresh eyes, then commit and push.
