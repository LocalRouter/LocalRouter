# Fixes from the review of the whole codebase

A review of every area of the code (2026-12-26) found 346 confirmed problems:
56 high, 168 medium and 122 low; 67 of them concern security. Many are the same
problem found from two sides. Four were fixed in `017b593c`. This plan covers
the rest. The result is released as 0.0.214.

## How

Six lines of work run side by side, each in its own worktree and on its own
branch (`fix/review-a` to `fix/review-f`), so that no two of them edit the same
files. Within a line, one group of findings follows the other.

| Line | Groups |
|---|---|
| a | chat translation of the providers; HTTP client, provider registry, OpenAI; router, limits, statistics |
| b | guardrails and request pipeline; Responses, batches, media; MCP endpoints and TLS |
| c | MCP transports and sign-in; MCP gateway; event relay; MCP via LLM |
| d | configuration, startup, storage; clients and approvals; commands for providers and MCP; launcher |
| e | engines, coding agents, local models; memory, compression, utilities; proxy and secrets |
| f | approvals and settings pages; Try It Out, Marketplace, Memory pages; app, website, packaging |

For every group:

1. Check each finding against the code as it is, then fix the cause.
2. Add a test that fails without the fix, wherever one can be written.
3. A second reader who did not write the change looks for bugs in it, for
   findings left out, and for missing tests, and corrects them.

Rules for the fixes:

- A setting does what its label says. A fix that enforces a setting the user
  already chose needs no question; one that changes a default, removes
  something or needs action by the user is listed and asked about first.
- Existing configuration and data keep working. Formats on disk stay readable.
- No fix may weaken a protection to repair a function.

## After the groups

1. Merge the branches into `master` with merge commits.
2. Plan review: every finding is fixed, or listed with the reason why not.
3. Test coverage review and bug hunt over the merged change.
4. All local checks: Rust workspace, desktop frontend, browser and phone UI
   tests, website, packaging scripts, Android and iOS builds.
5. Hosted checks, release 0.0.214, upgrade of the Mac and the phone.

## Added while the work ran

- Browser sign-ins and links did not open on the phone: the frontend asked a
  part of the shell plugin that starts desktop programs. All links now go
  through the command `open_link`. On Android a foreground service keeps the
  app from being paused while the browser is in front, so it hears the return
  from a sign-in.
- The Android app is attached to every release as `LocalRouter_android.apk`
  (`.github/workflows/android.yml`), and the website offers it for download.
  That page goes online after the first release that has the file.

## Result

All 346 findings are fixed; a few had been fixed by an earlier group already.
Each group was read again by someone who had not written it, who corrected
gaps and added tests.

Found while the branches were merged and tested:

- The end of a large websocket message could stay in the TLS buffer of the
  HTTPS proxy until something else was sent, and the conversation hung. One
  test hung in about 3 of 100 runs; it now has a test of its own that fails
  every time without the fix.
- The event relay asked a local MCP server for events before its handshake was
  finished, and slow servers got stuck.

### What users notice

Protection:

- *Ask* and *Off* hold everywhere: for images, embeddings and audio, for
  resources and prompts of MCP servers, for other spellings of a model name,
  and on `/v1/completions`. Clients on *Ask* can see popups they did not see
  before.
- Coding agents in Supervised mode, the default, ask before each tool that can
  change something. Without an answer it is denied after 24 hours.
- Guard models that fail or answer off-format raise a guardrail error instead
  of letting the request pass.
- `~/.localrouter` is closed to other users of the machine.
- Remote tokens need more grants for a few commands (Configuration to delete or
  save replay data, Secrets to get a client's start command).

Reliability:

- A damaged or newer `settings.yaml` is no longer replaced by defaults. The app
  says what is wrong and leaves the file alone.
- Auto routing moves on when a provider is rate limited or down. A single
  model's own 4xx answers reach the client.
- Stopping a local MCP server ends every process it started.
- A spent cost limit keeps refusing requests until spending leaves its window;
  token limits that had no effect now work.

Changed behaviour to know of:

- Newer Claude models get 32,000 output tokens instead of 4,096 when the client
  sets no limit.
- JSON output formats take effect on Claude, Gemini, Cohere, Ollama and local
  servers.
- Prompt compression works again after a restart where it was switched on.
- Memory transcripts left over from earlier runs are archived, and summarized
  if that is configured, at the first start.
- Of two MCP servers with the same tool prefix, the second is renamed once.
- `.deb`, `.rpm`, `.flatpak` and `.snap` installs say when there is a new
  version. `.msi` installs no longer install updates by themselves.

### Left as it is

- An empty answer of Llama Guard still counts as safe.
- The approval popup offers to edit requests for images, embeddings and audio,
  where an edited request is then refused with an explanation.
- The price of audio and images is not known, so they take nothing from a
  credit budget.
- After a subscription to a server's events has closed, what was missed is
  reported as a gap and not fetched again.

### Checks

Run on macOS with everything merged: Clippy without warnings, 6,232 Rust tests,
289 unit tests, 25 script tests, all browser suites except the one that drives
the native app (`playwright.config.ts`), the website build with its browser
checks, `cargo check` for iOS and a full Android build. Not tried on a phone
yet: the browser sign-in.
