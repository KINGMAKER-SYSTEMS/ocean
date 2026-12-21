# Unit-test ToolExecutionResult projected path (#2053)

worktree: factory/2053-ocean-runtime-types-rs-unit-test-4232c1
date: 2026-12-20
time: 00:00 UTC
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-runtime

Added types.rs tests for ToolExecutionResult::with_projection, into_parts and recovery_artifact_id, including the Debug no-content guarantee.

Validation: `cargo test --locked -p ocean-runtime --lib types::` passed 14 tests; rustfmt check clean.
