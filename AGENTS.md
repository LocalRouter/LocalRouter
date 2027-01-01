# LocalRouter - Project Guide

Local OpenAI-compatible API gateway with intelligent routing, multi-provider support, and MCP integration.

**Stack**: Rust/Tauri 2.x (backend), Axum (server), React/TypeScript (frontend)

## Commit and push

- Always commit and push your completed, validated work to the current branch's configured upstream unless the user explicitly instructs otherwise.
- The user has given standing authorization to push; do not ask for confirmation each time.
- Stage your task's changes and automatic catalog updates as described under Updating the Model Catalog. Preserve unrelated user changes.
- Use a normal push, never a force push. If pushing fails, investigate and resolve it without discarding others' work; report any unresolved blocker.

## Critical Rules

### Tauri Conventions
- Backend: **snake_case** params (`client_id: String`)
- Frontend: **camelCase** in `invoke()` (`{ clientId: "..." }`)
- No native dialogs (`window.confirm`) - use Radix UI `AlertDialog`

### Logos and Icons
- **Never use placeholder emojis, random symbols, or invented logos** for providers, services, or UI icons, including fallbacks and demos.
- Find official logos in the project's upstream repository or official website. Bundle assets locally and record their sources and licenses; never load remote logos at runtime.
- When no official logo is available, use an established icon from the project's UI icon system (such as the generic provider icon). Do not substitute unrelated branding or starter-template assets.

### Adding/Modifying Tauri Commands

When creating or modifying a Tauri command, update **all locations**:

1. **Rust backend.** Decide first where the command runs:

   - **On the server** (almost everything): `crates/lr-core/src/control/commands*.rs`,
     with `#[command]` from `lr_core_macros`. Add it to the table in
     `crates/lr-core/src/commands.rs` under the grant a remote caller needs.
     A command that returns a stored credential also needs `Secrets`; one that
     can make the machine run a program needs `Manage`. If that depends on
     its arguments, add the rule to `crates/lr-core/src/api/grants.rs`.
     It must not open windows, dialogs or a browser, or read files at a path
     picked on the UI's machine.
     ```rust
     #[derive(Serialize)]
     pub struct MyResult { pub field: String }

     #[command]
     pub async fn my_command(my_param: String) -> Result<MyResult, String> { ... }
     ```
   - **On the machine of the UI** (windows, clipboard, saved servers, app
     updates, start at login): `src-tauri/src/ui/commands.rs`, with
     `#[tauri::command]`, registered there. Answer it for the browser UI in
     `src/browser/bridge.ts`, or hide what uses it with `isBrowserUi()`.

     The phone app registers the same commands: keep them compiling with
     `cfg(mobile)`.

2. **TypeScript types** (`src/types/tauri-commands.ts`)
   ```typescript
   // Response type (top of file, with other response types)
   /** Rust: crates/lr-core/src/control/commands.rs - MyResult struct */
   export interface MyResult { field: string }

   // Request params (bottom of file, in "Command Parameters" section)
   /** Params for my_command */
   export interface MyCommandParams { myParam: string }
   ```

3. **Demo mock** (`website/src/components/demo/TauriMockSetup.ts`)
   ```typescript
   'my_command': (args): MyResult => ({
     field: 'demo value',
   }),
   ```

4. **Usage in frontend**
   ```typescript
   import type { MyResult, MyCommandParams } from '@/types/tauri-commands'
   const result = await invoke<MyResult>('my_command', params satisfies MyCommandParams)
   ```

**Type sync checklist:**
- [ ] Response type added/updated (matches Rust return struct)
- [ ] Request params type added/updated (camelCase, matches Rust params)
- [ ] Optional fields: `Option<T>` in Rust → `T | null` in TypeScript
- [ ] Enums: `#[serde(rename_all = "snake_case")]` in Rust
- [ ] Mock handler returns data matching response type
- [ ] Run `npx tsc --noEmit` to verify types

### Local Validation and On-Demand CI (CRITICAL)

Ordinary pushes to `master` do not start hosted CI. Pull requests targeting
`master` still run CI automatically; `ci.yml` also supports `workflow_dispatch`.
Run the checks appropriate to the changed code locally before committing and
pushing. A successful push does not establish that hosted CI passed, and an
absent CI run after a `master` push is expected.

For Rust/workspace changes, use the rustup stable toolchain rather than a
system/Homebrew compiler:

```bash
rustup update stable
rustup run stable cargo clippy --workspace --all-targets -- -D warnings
rustup run stable cargo fmt --all -- --check
rustup run stable cargo test --workspace
```

If Homebrew comes first on `PATH`, prepend
`$(rustup run stable rustc --print sysroot)/bin` to `PATH` and set `RUSTC` to
`$(rustup which --toolchain stable rustc)` for these checks. Confirm the actual
compiler path. Hosted checks install the latest stable toolchain, so local
validation must use the same compiler; the local Clippy command also includes
all targets.

For desktop frontend changes, install dependencies using `npm ci` when needed,
then run `npm run test:unit` and `npm run build`. For changes to the server
switcher, `src/browser/` or the control API, also run
`npx playwright test --config=tests/e2e/servers.config.ts` and, after
`npm run build` and `cargo build -p localrouterd`,
`npx playwright test --config=tests/e2e/browser-ui.config.ts`. For changes to
navigation, dialogs, approvals or anything in `src-mobile/`, also run
`npx playwright test --config=tests/e2e/phone-ui.config.ts`. For changes to
Rust code behind `cfg(mobile)`, build the app (`docs/MOBILE.md`): the workspace
checks do not compile it. For packaging script changes,
run `python3 -B -m unittest discover -s tests/scripts -v`.

For website or shared frontend changes, ensure root and website dependencies
are installed (`npm ci` and `npm --prefix website ci` when needed), then run
`npm --prefix website run build:check`. The website embeds root `src/` code and
copies `public/icons/`, so changes to those shared inputs also need this check.
Documentation-only changes outside these build inputs do not require a full
Rust build; report the checks actually performed and any checks left unrun.

Do not dispatch hosted CI after every completed task, and do not wait for a CI
run after an ordinary `master` push. Dispatch only when the user requests
hosted validation or as part of an explicitly authorized release validation.
When hosted validation is requested, record the intended commit SHA, dispatch
`ci.yml` against its branch, find the resulting `workflow_dispatch` run with
that exact `head_sha`, and watch that run by ID. A green run for another commit
does not validate the task. Inspect automatic PR checks for the current PR SHA
when working on a pull request.

Website publication is independent of Rust CI: `deploy-website.yml` builds and
deploys automatically only when website/shared frontend/build inputs change on
`master`, and also supports manual dispatch. Do not assume a backend-only push
publishes the website. Dispatch website deployment only when deployment is
requested. Application releases remain explicit `release.yml` dispatches; the
existing release-triggered Docker/package delivery remains part of a release.

### Privacy Policy (CRITICAL)
- **No telemetry** - zero analytics or tracking
- **No external assets** - all bundled at build time
- **Local-only default** - localhost API, restrictive CSP
- Network requests only via: user actions, optional update checks
- **Violations are critical bugs**

---

## Project Structure

### Backend (~67k LOC, multi-crate workspace)

Backend logic lives in `crates/`. `lr-core` is the whole server without a UI.
Two programs run it: the desktop app (`src-tauri`, a Tauri shell) and
`localrouterd` (no UI, no Tauri). The desktop app runs the core in its own
process (the built-in server) or controls another LocalRouter through the
control API; as its background service it runs the core without a window
(`localrouter --server`); the user switches in the sidebar. No crate under `crates/` may
depend on Tauri (a test in `lr-events` checks this).

```
crates/
├── lr-core/        # The server without a UI: startup/, control/ (commands, tray
│                   # model, approvals), commands.rs (command table), api/ (control API)
├── lr-core-macros/ # #[command] and command_table!
├── lr-control/     # Control API: protocol, grants, client
├── lr-service/     # Background service per system: launchd, systemd, Windows Run key
├── localrouterd/   # The server as a program of its own, for machines without a UI
├── lr-events/      # EventSink: how crates tell UIs about changes
├── lr-server/      # Axum, OpenAI API, OpenAPI (routes/, middleware/, openapi/)
├── lr-providers/   # 19 providers, feature adapters, OAuth (features/, oauth/)
├── lr-mcp/         # MCP proxy (bridge/, gateway/, transport/)
├── lr-monitoring/  # 4-tier metrics, logging
├── lr-config/      # YAML config, validation, migration
├── lr-router/      # Rate limiting, routing engine, decision-model policies
├── lr-clients/     # Unified client system
├── lr-catalog/     # Model catalog and pricing
├── lr-passwords/   # Password managers: one adapter each, unlocking, locking, search
└── ...             # skills, memory, guardrails, oauth, types, utils, more

src-tauri/src/
├── backend/        # Saved servers, switching, connection, relay to a remote gateway,
│                   # installing the background service
├── background.rs   # Server mode of the app (`--server`)
├── ui/             # Commands of this machine, tray, approval windows
├── updater/        # App updates
├── mobile.rs       # The app on phones; ui/phone/ and backend/phone.rs belong to it
└── cli.rs          # CLI entry

src-mobile/         # Android and iOS: Tauri configuration, native projects (gen/)
```

On phones the crate is built with `cfg(mobile)` instead of `cfg(desktop)`; its
`build.rs` sets both. The phone app is the same frontend: below 768 px it shows
a bottom bar and one pane at a time (`src/hooks/use-narrow.ts`,
`ResizablePanelGroup` with `detailOpen`). `src/lib/host.ts` tells the phone app
from the desktop app. Use `serverOnPhone` from `useServerConnection()` to leave
out what a server on a phone cannot do: it starts no other programs.
Build and limits: `docs/MOBILE.md`.

### Frontend (~28k LOC)
```
src/
├── views/          # dashboard, clients, resources, mcp-servers, settings, try-it-out
├── components/     # ui/, wizard/, connection-graph/, shared/
├── hooks/          # Custom React hooks
├── browser/        # The same UI in a browser: sign-in, Tauri stand-in over the control API
└── utils/          # Helpers
```

### Key Locations
- Config: `crates/lr-config/`
- API server: `crates/lr-server/`
- Providers: `crates/lr-providers/`
- MCP: `crates/lr-mcp/`
- OpenAPI: `crates/lr-server/src/openapi/`
- Password managers: `crates/lr-passwords/` (adapters; a new one is an entry in
  `kinds.rs`), `crates/lr-core/src/passwords/` (MCP tools, redaction, prompts),
  page `src/views/password-managers/`. Their secrets are `SecretField`s, which only
  the redaction turns into text
- Commands of the server: `crates/lr-core/src/control/`, table in `crates/lr-core/src/commands.rs`
- Commands of the UI's machine: `src-tauri/src/ui/commands.rs`
- Control API: `crates/lr-core/src/api/` (user guide: `docs/REMOTE_SERVER.md`)

---

## Commands

```bash
cargo tauri dev              # Dev mode (dev ports 33625/33626, ~/.localrouter-dev/)
cargo test && cargo clippy   # Test and lint
cargo build --release        # Production build

# Dev helper - avoid keychain prompts
export LOCALROUTER_KEYCHAIN=file  # WARNING: plain text secrets!
```

### Running the dev app (which mode to use)

**Default to `cargo tauri dev --no-watch`** when iterating with an agent.
Plain `cargo tauri dev` watches `src-tauri/` and does a **full Rust
recompile + app restart on every backend edit** — disruptive when making many
edits in a row. `--no-watch` disables that Rust file-watcher, so:

- **Frontend edits** (`.tsx`/`.ts`) still **hot-reload instantly** via Vite HMR
  (the `beforeDevCommand: npm run dev` server is independent of the watcher).
- **Backend edits** do **not** auto-rebuild — restart the app deliberately when
  a Rust change needs to go live.

```bash
cargo tauri dev --no-watch   # preferred: no backend auto-rebuild, frontend still HMRs
cargo tauri dev              # only when you WANT auto-rebuild on Rust changes
```

Dev ports: app/server `33625`, HTTPS inspection proxy `33626`, control API
`33627` when it has a port of its own (release builds: `3625`, `3626`, `3627`).
By default it answers on the server's port, under `/control`. It is off by
default in the app and always on in `localrouterd`.

To work on the server without the app, or on the browser UI:

```bash
npm run build                                  # the UI it serves
cargo run -p localrouterd -- --ui-dir dist     # then open https://127.0.0.1:33625/control/
cargo run -p localrouterd -- token create dev  # the token to sign in with
```

It uses the same config directory as the dev app, and only one of them can
run on it at a time; `LOCALROUTER_ENV=<name>` gives it its own.

## API Endpoints (port 3625)

| Endpoint | Description |
|----------|-------------|
| `GET /v1/models` | List models |
| `POST /v1/chat/completions` | Chat (streaming) |
| `POST /v1/completions` | Completions |
| `POST /v1/embeddings` | Embeddings |
| `POST /v1/audio/transcriptions` | Speech-to-text (STT) |
| `POST /v1/audio/translations` | Speech-to-English translation |
| `POST /v1/audio/speech` | Text-to-speech (TTS) |
| `POST /v1/systemone` | System One typed decisions (TypeSafe Jev wire format; native or translated onto chat) |
| `POST /mcp/*` | MCP proxy |
| `GET /openapi.json` | OpenAPI spec |
| `GET /health` | Health check |

---

## Documentation

Plans in `./plan/` directory (260+ dated documents — the newest files are the
current source of truth). Key files:
- `plan/2026-01-14-ARCHITECTURE.md` - System design
- `plan/2026-01-17-MCP_AUTH_REDESIGN.md` - Client architecture

Note: `plan/2026-01-14-PROGRESS.md` is historical (abandoned 2026-01-21) —
do not use it for feature tracking.

---

## Development Workflow

1. Check the newest dated files in `plan/` for current work and context
2. Read relevant architecture docs
3. Implement with tests
4. Run the applicable local checks under Local Validation and On-Demand CI; record results before pushing
5. Commit with Conventional Commits: `<type>(<scope>): <description>`
6. **Always commit and push your own completed, validated changes at the end of a task** — stage your task's changes and automatic catalog updates, preserving unrelated user changes. The user has given standing authorization to push; see Commit and push above. Honor an explicit instruction not to push.

**Types**: feat, fix, docs, test, refactor, chore

### Plan Documentation (CRITICAL)

Every implementation plan **must** be saved to `./plan/` and every plan **must** include the mandatory final steps below.

#### First Steps (BEFORE any code)

The **very first part** of every plan must use the **todo list to keep track of progress**. Create tasks for each step of the plan so progress is visible and trackable throughout implementation.

Then, **save the plan** before writing any code using `copy-plan.sh`:
  ```bash
  ./copy-plan.sh <claude-plan-name> <SHORT_DESCRIPTION>
  ```
  Example: `./copy-plan.sh iridescent-stargazing-whale MONITOR_EVENT_REDESIGN`

#### Final Steps: Review, Test, Bug Hunt (AFTER implementation)

Every plan **must** include these mandatory final steps after all implementation is complete:

1. **Plan Review**: Review the plan against the implementation — identify any missed changes, behaviors, or edge cases that were specified in the plan but not yet implemented, and implement them
2. **Test Coverage Review**: Review code coverage for all new/modified code — add tests for any uncovered paths, edge cases, or error handling
3. **Bug Hunt**: Re-read the implementation code with fresh eyes specifically looking for bugs — off-by-one errors, race conditions, missing error handling, incorrect state transitions, etc.
4. **Commit and push**: Commit and push your completed, validated changes — stage your task's changes and automatic catalog updates, preserving unrelated user changes. Follow the standing authorization under Commit and push above unless the user explicitly instructs otherwise.

### OpenAPI Requirements
When modifying endpoints:
1. Add `#[utoipa::path]` annotation
2. Register types in `server/openapi/mod.rs`
3. Add `ToSchema` derive to request/response types
4. Verify at http://localhost:3625/openapi.json

---

## Providers (19)

Anthropic, Cerebras, Cohere, DeepInfra, Gemini, Groq, LMStudio, Mistral, Ollama, OpenAI, OpenRouter, Perplexity, TogetherAI, xAI, plus OpenAI-compatible generic

**Feature adapters**: prompt_caching, json_mode, logprobs, structured_outputs

**System One (decision) providers**: TypeSafe (hosted Jev) and a generic
"System One compatible" provider (`crates/lr-providers/src/systemone/`), plus
the Local Embedded engines in `crates/lr-providers/src/embedded/`: **Ollaya**
(`ollaya.rs`, one engine serving Ollaya's whole model library — Laya, Kev,
Decider, Von, Winnow, NLI, … — downloaded by LocalRouter at a pinned release,
`lr_engines::OLLAYA_VERSION`; its Models tab is the built-in `LIBRARY` plus
models Ollaya published since, read daily from its repository by
`embedded/ollaya_registry.rs`), and Laya, Kev, Von and Decider on their own
engines. The dedicated engines stay offered for their GPU support: on Apple
Silicon Ollaya runs Kev, Decider and Von on the CPU (fp32 ONNX; its MLX engine
does not run their layouts), measured 70–160x (Kev, Decider) and ~18x (Von)
slower than their own engines. Decision
providers answer only `/v1/systemone` (`supports_chat() == false`, models carry
`Capability::Decision`). Ollama's decision models (0.35+, `decision` in its
capabilities, e.g. `nimble`, `tev1`) answer natively too, per model; its chat
models are translated. Chat providers answer `/v1/systemone` through the
router's translation (`crates/lr-router/src/systemone.rs`): letter mode with
token logprobs when `supports_feature("logprobs")` (OpenAI, TogetherAI,
llama.cpp), JSON mode otherwise. `systemone.emulation: off` restricts the
endpoint to native providers.

---

## Updating the Model Catalog

Where each provider's model list comes from, and how to refresh it when a
provider ships new models. Most providers self-update; only a few carry a
hardcoded list that can go stale.

### 1. models.dev snapshot (shared pricing/metadata) — `lr-catalog`

`crates/lr-catalog/catalog/modelsdev_raw.json` is an **auto-generated,
build-time** snapshot of the [models.dev](https://models.dev) catalog. It
backs pricing and metadata for every catalog-aware provider. Do **not**
hand-edit it. Refresh it (network happens at build time only — never at
runtime):

```bash
LOCALROUTER_REBUILD_CATALOG=1 cargo build -p lr-catalog   # re-fetches + rewrites the JSON
```

The build automatically refreshes this snapshot when its cached data is older
than 7 days. **Always include automatic updates to the tracked
`crates/lr-catalog/catalog/modelsdev_raw.json` in your normal commit and push**,
including updates already present when your task starts. The user has explicitly
authorized checking in these generated catalog updates; do not leave them behind
as unrelated work or ask for separate approval. Do not hand-edit the snapshot or
force a refresh just to create a change.

`catalog/.last_fetch` and generated `catalog/catalog.rs` are ignored build
artifacts; do not force-add them. `LOCALROUTER_SKIP_CATALOG_FETCH=1` forces
cache-only / offline builds when that is needed for validation.

### 2. Dynamic providers — nothing to do

OpenAI (public API), Anthropic, Gemini, Groq, Cerebras, Cohere, DeepInfra,
Mistral, OpenRouter, TogetherAI, xAI, and the local providers
(Ollama, LMStudio, gpt4all, …) fetch their model list live from the
upstream `GET /models` (or `/api/tags`) endpoint. They surface whatever the
provider returns, so **new models appear automatically** — no code change.
Any hardcoded `get_known_models()` in these files is only an offline/pricing
backstop, not the served list.

- **Anthropic** is dynamic but curates display names via a `match` in
  `get_model_info` (`crates/lr-providers/src/anthropic.rs`). Unknown ids are
  **not** dropped — `model_info_from_api` falls back to catalog/`display_name`
  defaults — so a new Claude model lists without a code change. Add a `match`
  arm only to give a known model nicer curated metadata.

### 3. ChatGPT Plus/Pro (Codex backend) — hardcoded fallback to sync

This provider's primary path is dynamic (`GET
chatgpt.com/backend-api/codex/models`, OAuth-gated). The **offline fallback**
list `chatgpt_plus_fallback_models()` in `crates/lr-providers/src/openai.rs`
must mirror codex-rs's authoritative
`codex-rs/models-manager/models.json` — specifically the entries marked
`visibility: "list"`. To refresh it, pull the upstream file and copy the
list-visible slugs / display names / context windows:

```bash
gh api repos/openai/codex/contents/codex-rs/models-manager/models.json \
  --jq '.content' | base64 -d | \
  python3 -c 'import json,sys; [print(m["slug"], m["context_window"], m["display_name"]) for m in json.load(sys.stdin)["models"] if m.get("visibility")=="list"]'
```

Use the **codex** context windows (they are the backend-specific caps — do
**not** pull these from models.dev, whose same-named public-API models
advertise a larger window). The test
`chatgpt_plus_fallback_list_covers_codex_visible_models` guards this list.

### 4. Perplexity — models.dev only

No public `/models` endpoint. The served list comes from the models.dev
snapshot (registered `CatalogOnly`), so refresh it via step 1. The in-code
`get_known_models()` is only a backstop.

---

## Environment

Config and data directory (`lr_utils::paths::config_dir`), the same on every
platform, under the user's home directory:

**Dev** (debug builds): `~/.localrouter-dev/`
**Prod** (release builds): `~/.localrouter/` (Windows: `%USERPROFILE%\.localrouter\`)
**Override**: `LOCALROUTER_ENV=<name>` uses `~/.localrouter-<name>/`

`settings.yaml` holds the config. On macOS, `~/Library/Application Support/LocalRouter/`
is not the live data directory.

---

## Windows XP Demo (Website)

The website includes a Windows XP demo that showcases LocalRouter. The source is in a separate repo.

### Source Location
- **Repo**: `/Users/matus/dev/winXP` (external, not part of this repo)
- **Key files**:
  - `src/WinXP/apps/LocalRouter/index.js` - LocalRouter app component
  - `src/WinXP/apps/index.js` - App registry and icons
  - `src/WinXP/Footer/TrayMenu.js` - System tray menu (synced with `crates/lr-core/src/control/tray_menu.rs`)
  - `src/WinXP/Footer/index.js` - Taskbar with tray icon
  - `src/assets/windowsIcons/localrouter.svg` - LocalRouter icon

### Build & Deploy
After editing the winXP repo, always run the build script:

```bash
./scripts/build-winxp.sh
```

This script:
1. Builds winXP with `homepage: /winxp` for correct asset paths
2. Copies build to `website/public/winxp/`
3. Updates index.html with LocalRouter metadata

### Important Notes
- The tray menu should stay in sync with `crates/lr-core/src/control/tray_menu.rs`
- Uses mock data for demo purposes (clients, strategies, MCP servers, skills)
- The LocalRouter app embeds `/demo` in an iframe

---

**Version**: 0.1.0 | **License**: AGPL-3.0-or-later | **Updated**: 2026-10-02
