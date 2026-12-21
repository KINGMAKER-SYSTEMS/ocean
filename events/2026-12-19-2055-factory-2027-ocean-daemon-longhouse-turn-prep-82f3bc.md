# Test Longhouse project skill resolution (#2027)

worktree: factory/2027-ocean-daemon-longhouse-turn-prep-82f3bc
date: 2026-12-19
time: 20:55 UTC
agent: codex-rt (codex)
type: test
area: ocean-daemon

Covered missing and empty cwd defaults, mismatched checkout grants, and the Codex, OpenCode and Claude skill source mappings.

Validation: `cargo test -p ocean-daemon longhouse_turn_preparation::` passed all 6 tests. The changed Rust file passed rustfmt.
