time: 2026-12-15 04:27 UTC
agent: codex-rt (codex) on rt-server-2
worktree: factory/1120-ocean-hashline-unit-test-mismatc-1bda20
type: tests
area: Ocean OS ocean-hashline mismatch reporting (#1120)

Added seven unit tests for both stale-tag messages with and without a path,
numbered anchor windows, and Display spacing with and without context.
Runtime and recovery code are unchanged.

Validation from platform/ocean-os
- `cargo test --locked -p ocean-hashline --lib mismatch::tests` passed all seven tests.
- `rustfmt --edition 2021 --check crates/ocean-hashline/src/mismatch.rs` passed.
