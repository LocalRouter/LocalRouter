# Usage-limit resets: see them, use them, auto-use them at the limit; tray menu revamp

Status: implemented (2026-12-10). The reset-mark style is pending the user's choice.

## Todo

- [x] 0. Check client retry behavior (Claude Code, Codex) against current source
- [x] 1. Read reset inventory (Codex, Claude) into `lr-usage`
- [x] 2. Redeem clients (Codex, Claude)
- [x] 3. Per-account reset guard (single-flight, grace window, re-arm)
- [x] 4. Structural detection of usage-limit responses
- [x] 5. Gateway path: retryable status
- [x] 6. Proxy path (HTTP and Codex websocket): retryable status
- [x] 7. Config, Tauri commands, TS types, demo mock
- [x] 8. Tray: Usage row + submenu, Clients row + submenu, Copy URL removed, reset mark on usage panels
- [x] 9. Dashboard card: resets, Reset now (AlertDialog), Auto-reset switch; Appearance: reset-mark style
- [x] 10. Plan review, test coverage review, bug hunt, commit and push

## Decisions (from the user)

- Use **only a retryable status**. LocalRouter never holds or replays a request: the client's own retry brings it back, and the client's own model selection decides where it goes. Router fallback is out of scope.
- Ship Claude (no experimental gate).
- The usage-limit hit that triggers a reset, and every hit during the reset and the grace period after it, gets the retryable status. After grace, hits pass through unchanged. A further automatic reset needs a reading with at least 10 % of the limit left first.

## Upstream APIs

| Provider | Read | Use | Standing |
|---|---|---|---|
| ChatGPT / Codex | `GET /backend-api/wham/usage` → `rate_limit_reset_credits.available_count`; `GET /wham/rate-limit-reset-credits` → credits list | `POST /wham/rate-limit-reset-credits/consume` `{redeem_request_id, credit_id?}` → `code` | Official open-source client (`openai/codex` backend-client). One credit clears every window. |
| Claude Pro/Max | `GET /api/oauth/usage?cedar_ember=1&at_wall=1&skip_spend=1` → `cedar_ember.grants[]`, `juniper_tide` | `POST /api/organizations/{org}/reset_rate_limits` `{program: juniper_tide}` or `{program: cedar_ember, grant_id, request_id}` → `result` | Unofficial (reverse-engineered from Claude Code). Sent with a `claude-cli/<version> (external, cli)` User-Agent. The version is the one seen on proxied Claude Code traffic, or a pinned fallback. The org comes from `/api/oauth/profile`. |

## Retry behavior of the clients (from their source)

- **Codex**: never retries a 429 `usage_limit_reached`. It retries 5xx with `Retry-After` (4 HTTP retries × 5 stream retries). Over the websocket, a wrapped `{"type":"error","status":503,"headers":{"retry-after":…}}` is retried the same way.
- **Claude Code**: does its own retries (10 by default). It never retries a 429 for Pro/Max logins, even with `x-should-retry`. It retries ≥500 and honors integer `Retry-After` ≤ 60 s. A 529 / `overloaded_error` sends it down a fallback-model path, so that shape is avoided.
- So LocalRouter answers with **503 + `Retry-After: 10`**:
  - Anthropic body: `{"type":"error","error":{"type":"api_error",…}}`
  - OpenAI body: `{"error":{"type":"server_error",…}}` (no `code`)

## Guard (`crates/lr-usage/src/resets.rs`)

```
Armed ──limit hit, auto on, a reset that clears the window──▶ Redeeming (one POST, spawned)
  ▲                                                     ok │      │ refused / failed
  │ reading ≥ rearm% left (after the reset settled)        ▼      │
  └──────────────── Spent ◀── grace ends ── Grace (60 s) ◀─┘      │
                      ▲                                           │
                      └───────────────────────────────────────────┘
```

- The Armed → Redeeming transition happens under the guard mutex, so concurrent hits use exactly one reset. Manual "Reset now" goes through the same transition: manual and auto cannot both spend.
- Redeeming / Grace → retryable 503. Spent, or Armed without auto (or without a matching reset) → pass through.
- A recovery seen during grace re-arms once grace ends. Readings from before the reset settled are ignored.
- The Claude offer is chosen by the limiting window from `anthropic-ratelimit-unified-representative-claim`. The free weekly session reset is preferred, then the grant that expires first. A session reset is never used for a weekly limit.

## Detection

- Claude: 429 + `anthropic-ratelimit-unified-status: rejected`.
- ChatGPT: 429 + body `error.type == "usage_limit_reached"`. Over the websocket, the same check runs on the wrapped error event.
- Subscriptions only (`anthropic` / `openai`).

## Wiring

- Proxy:
  - `lr-proxy/src/transport.rs` reads a subscription 429 body (≤256 KB, 10 s) and either returns the retryable 503 or serves the buffered body.
  - `websocket.rs` rewrites the wrapped error event.
- Gateway: `lr-providers/src/http_client.rs` `UsageObserverMiddleware` swaps in the 503. It reaches the client as a 502 with `Retry-After`.
- App: `src-tauri/src/ui/usage_resets.rs` (`AppResetExecutor`) uses these logins:
  - **ChatGPT**: LocalRouter's login, or Codex's
  - **Claude**: Claude Code's login, which needs "Use Claude Code and Codex logins"
- Poller: fetches the Codex credit list when the count is > 0.
- Config (`usage_tracking`):
  - `auto_reset_accounts` — changed only via `set_usage_auto_reset`, and kept across stale settings saves
  - `reset_grace_secs` (60)
  - `reset_rearm_remaining_percent` (10)
  - `ui.tray_stats.reset_indicator` (`dot` | `arrow` | `tank` | `off`)
- Commands: `redeem_usage_reset {accountId, offerId}` → `ResetEvent`; `set_usage_auto_reset {accountId, enabled}`.

## Tray

- The **Usage** row reads `Usage  Claude 20% · Codex 10%`: each subscription at its fullest window, following used/remaining. Its submenu has:
  - the request lines
  - per subscription: its windows, `↻ N resets available · next expires …`, a status line, **Reset now**, and **✓ Auto-reset at limit**
- The **Clients** row opens the client submenus and **Add & Copy Key**.
- The top-level **Copy URL** is removed.
- Usage panels get a reset mark in a column beside the content: an outline means available, filled means armed. The style is chosen in Settings → Appearance.

## Not covered

- No e2e test drives the proxy or gateway path with a real upstream, because host classification needs the real provider hosts. The decisions they call (`detect_limit_hit`, `on_limit_hit`, `retryable_response`, `retryable_ws_event`) are unit-tested.
- Mid-stream SSE limit errors pass through unchanged. They do not trigger a reset.
