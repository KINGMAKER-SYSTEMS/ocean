# Context history compaction tests (#1840)

- worktree: factory/1840-ocean-runtime-context-checkpoint-98a5da
- date: 2026-12-19
- time: 13:35 UTC
- agent: codex-rt (codex)
- type: test
- area: platform/ocean-os/crates/ocean-runtime

Added tests for unchanged default and zero-prefix projections, repeated compaction after an append, and preserving a tool call when its result would be the first retained message.

Validation: `cargo test -p ocean-runtime context_checkpoint::` passed all 11 tests. The file passed rustfmt.
