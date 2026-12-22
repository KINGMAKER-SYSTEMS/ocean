# Fix strict clippy errors in ocean-runtime lib test build

- worktree: factory/2234-fix-strict-clippy-errors-in-ocea-d0a5ff
- date: 2026-12-21
- time: 11:00 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-runtime (#2234, part of #2205)
- validation: `cargo clippy --locked -p ocean-runtime --lib --tests -- -D warnings` from `platform/ocean-os` (no errors in ocean-runtime src/); `cargo test --locked -p ocean-runtime --lib`.

Drops a needless borrow in an `output_meta` test and moves the test-only `commit_gate` module to the end of `tools/hashline_edit.rs` (clears items_after_test_module), with a reasoned `allow(dead_code)` on the unused `Gate` helper. `commit_gate::take` and test `commit_write` are unchanged.
