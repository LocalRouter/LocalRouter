# Default provider endpoint relay

- [x] Identify native and retrieval opt-in gates and the four Client Settings cards.
- [x] Remove the cards and make explicit requests use supported provider adapters by default. Preserve existing provider/model permission checks, configured limits, privacy restrictions, and credential policies.
- [x] Review the plan against the implementation, including Try It Out and existing configs.
- [x] Review test coverage for default relay and retained policy controls.
- [x] Hunt for regressions in billing, authentication, resource ownership and provider capability filtering.
- [x] Validate, commit and push.

Legacy allowlists are ignored. A saved search model or explicit tool call cap
still applies. Without a saved or request cap, the upstream provider manages tool
call limits. The operation cards, privacy profile, and credential lifetime
card are removed from Client Settings. Saved privacy and credential policy
continues to apply. Try It Out uses provider capability information to show
specialized panels.

Validation on stable Rust 1.100.1: workspace Clippy with warnings denied and
formatting check passed. Desktop unit tests (161), desktop build, and website
build and static validation passed. Production Chrome confirmed all four
cards are absent from Client Settings and credential rotation is available.

The Rust workspace suite passed with 6,069 tests and 84 ignored. After
incorporating the concurrent gateway middleware fix, all 110 endpoint tests
passed again on the updated base.
