# Fix Anthropic sampling in Try It Out

- [x] Make temperature and Top P optional in Try It Out and omit unset sampling fields from its requests.
- [x] Apply Anthropic sampling rules to translated streaming and non-streaming requests.
- [x] Review test coverage and prove both reported request failures are resolved.
- [x] Review the implementation against the plan and reread for regressions in older models and other providers.
- [x] Run local checks, sign, commit and push.
- [x] Publish and verify the release and downstream jobs.
- [x] Reply to issue #35 with the released fix and close it as completed.

[Issue #35](https://github.com/LocalRouter/LocalRouter/issues/35) reports
that Anthropic rejects Try It Out requests that include both temperature and
Top P or include sampling controls on a model that no longer supports them.

Try It Out starts both controls in their provider-default state. Enabling a
control sends its value, including zero. Clearing it removes the field from
Chat Completions, Responses, and legacy Completions requests. The translated
Anthropic paths share a request builder. On Claude models that accept sampling
controls, Temperature takes precedence when both controls are set and thinking
is off. Older models with extended thinking receive Top P only in the allowed
range. Claude 4.7 and later models, Fable, and Mythos receive neither field.

The browser smoke test captured the outgoing Chat Completions request with
default, explicit, and cleared controls. The Anthropic regression test captured
upstream JSON for streaming and non-streaming requests, including older dated
models, newer models, and older models with extended thinking. Formatting,
workspace Clippy, all 161 frontend tests, the desktop and website builds, and
all seven packaging tests passed.
The Rust workspace suite recorded 6,065 passes, no failures, and 84 ignored tests.

## Release and issue

[LocalRouter v0.0.200](https://github.com/LocalRouter/LocalRouter/releases/tag/v0.0.200)
shipped signed source commit `7d619d8e` at release tag commit `ed5d95b2`.
[Hosted CI](https://github.com/LocalRouter/LocalRouter/actions/runs/47611198414)
and the [release workflow](https://github.com/LocalRouter/LocalRouter/actions/runs/47611202767)
passed. The 32 GitHub assets include Snap and Flatpak builds for both
architectures. All five updater signatures and their SHA-256 asset digests
verified, both macOS bundles passed signature and notarization checks, and
the Apple Silicon binary reported `localrouter 0.0.200`.

[Docker](https://github.com/LocalRouter/LocalRouter/actions/runs/47613662584)
passed startup on amd64 and arm64. Its two version tags and latest tag resolve
to the same image index. The Nix pin updated and the
[website](https://github.com/LocalRouter/LocalRouter/actions/runs/47611191702)
deployed. Package-manager repository publication is disabled in the workflow.

Posted the [release reply](https://github.com/LocalRouter/LocalRouter/issues/35#issuecomment-7452411445)
and verified that issue #35 was closed as completed.
