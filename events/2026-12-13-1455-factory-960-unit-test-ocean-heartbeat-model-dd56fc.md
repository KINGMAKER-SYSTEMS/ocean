time: 2026-12-13 14:55 EST
date: 2026-12-13
agent: codex
worktree: factory/960-unit-test-ocean-heartbeat-model-dd56fc
type: test
area: Ocean heartbeat model suggestions and configuration

Use character counts when applying the model suggestion edit-distance threshold.
Cover Levenshtein behavior, closest-model selection, Unicode thresholds, home
expansion, and generated configuration round trips.

Validation: `cargo test -p ocean-heartbeat --locked` passed all 9 tests;
`cargo clippy -p ocean-heartbeat --locked --all-targets -- -D warnings` and
`cargo fmt -p ocean-heartbeat -- --check` passed.
