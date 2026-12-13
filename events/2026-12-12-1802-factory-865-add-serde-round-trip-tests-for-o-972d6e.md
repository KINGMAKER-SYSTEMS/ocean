# Protocol serde round-trip review fixes (#865)

- worktree: factory/865-add-serde-round-trip-tests-for-o-972d6e
- date: 2026-12-12
- time: 18:02 UTC
- agent: ocean-codex
- type: test
- area: Ocean protocol wire types
- validation: `cargo fmt -p ocean-protocol -- --check`; `cargo test -p ocean-protocol types::tests` (3 passed)

Added Tool schema wire-shape coverage, model constructor assertions, and independent Kimi route rejection checks in response to review.
