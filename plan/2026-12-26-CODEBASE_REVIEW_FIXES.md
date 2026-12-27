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

## Result

To be filled in.
