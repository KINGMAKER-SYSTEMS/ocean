# Fix clippy errors in ocean-surface-ui test code

- worktree: factory/2190-surface-ui-fix-the-16-clippy-err-4afe9e
- date: 2026-12-21
- time: 03:47 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: apps/ocean-surface/crates/ocean-surface-ui tests (#2190)
- validation: `cargo clippy -p ocean-surface-ui --all-targets -- -D warnings` exits 0; wasm32 clippy exits 0; `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui` 1260 passed; cargo fmt applied.

Uses `std::slice::from_ref` in rooms.rs tests, struct-update initializers in observatory/domain.rs tests, and drops the unused `Cell` import in the daemon.rs test module.
