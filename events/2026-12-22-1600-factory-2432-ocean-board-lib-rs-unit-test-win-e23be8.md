# Unit-test ocean-board wins() directly

- worktree: factory/2432-ocean-board-lib-rs-unit-test-win-e23be8
- date: 2026-12-22
- time: 16:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-board (#2432)
- validation: `cargo test --locked -p ocean-board wins`; `cargo fmt -p ocean-board --check`.

Added test-only cases in `ocean-board/src/lib.rs` that call `wins` directly: empty slot, newer clock, equal clock keeps the first write, older clock, and Pending versus Confirmed ordering.
