# Generic password false positives

- [x] Reproduce the reported path and identifier in generic password assignments.
- [x] Improve the assignment value filter for conventional paths and identifiers with numeric components.
- [x] Plan review: compare behavior with the reported cases.
- [x] Test coverage review: exercise quoted and unquoted values and similarly shaped synthetic credentials.
- [x] Bug hunt: check path boundaries, credential formats, and guessability filtering.
- [x] Run applicable stable Rust checks.
- [x] Commit and push the validated fix.

Both values triggered `generic-password-unquoted` after a `password:` label on the unpatched scanner. Regression tests cover bare values, unquoted assignments, and quoted JSON properties, including synthetic passwords with the same punctuation.

The generic filter recognizes lowercase names with numeric suffixes across multiple words. It also recognizes relative file paths with an extension and path segments containing dates or version numbers. Rules for recognizable credential formats still match independently.

Validation passed on stable Rust 1.100.1: workspace tests with four test threads (6,128 passed, 86 ignored), workspace Clippy for all targets with warnings denied, and workspace formatting. Two MCP relay tests failed at default concurrency and passed both in the serial relay suite and in the workspace rerun.
