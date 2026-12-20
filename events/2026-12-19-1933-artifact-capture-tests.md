worktree: factory/1933-ocean-runtime-artifacts-rs-unit-bf6f6f
date: 2026-12-19
time: 19:00 EST
agent: codex
type: test
area: ocean-runtime

#1933 adds direct `ArtifactStore::put_capture` unit coverage for byte-budget and
entry-budget refusals, exact binary capture publication, and unpinned eviction.

Validation: `cargo test -p ocean-runtime artifacts::` passed (25 tests);
`cargo test --locked -p ocean-runtime --lib artifacts::tests` passed (25 tests);
`cargo fmt --check -p ocean-runtime` and
`cargo clippy --locked -p ocean-runtime --lib -- -D warnings` passed.
