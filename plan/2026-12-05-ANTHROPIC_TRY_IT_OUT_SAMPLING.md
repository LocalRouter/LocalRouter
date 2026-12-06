# Fix Anthropic sampling in Try It Out

- [x] Make temperature and Top P optional in Try It Out and omit unset sampling fields from its requests.
- [x] Apply Anthropic sampling rules to translated streaming and non-streaming requests.
- [x] Review test coverage and prove both reported request failures are resolved.
- [x] Review the implementation against the plan and reread for regressions in older models and other providers.
- [x] Run local checks, sign, commit and push.
- [ ] Publish and verify the release and downstream jobs.
- [ ] Reply to issue #35 with the released fix and close it as completed.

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
