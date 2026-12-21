worktree: factory/1968-ocean-longhouse-escrow-rs-unit-t-4bcf26
date: 2026-12-19
time: 20:00 UTC
agent: ocean-claude
type: test
area: ocean-longhouse

#1968 adds direct unit tests for `SqliteTitleRegistry::release` in escrow.rs: released status, idempotent second release, unknown title error, and refused `verify_title` after release.

Validation: `cargo test -p ocean-longhouse escrow::release` and `escrow::released`.
