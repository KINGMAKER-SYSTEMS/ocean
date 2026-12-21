# Fix strict clippy error in ocean-protocol prompt_capture_env test

- worktree: factory/2232-fix-strict-clippy-errors-in-ocea-444ba0
- date: 2026-12-21
- time: 03:11 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: fix
- area: platform/ocean-os/crates/ocean-protocol tests (#2232, part of #2205)
- validation: `cargo clippy --locked -p ocean-protocol --all-targets -- -D warnings` and `cargo test --locked -p ocean-protocol --test prompt_capture_env` from `platform/ocean-os`.

Drops the needless borrow in `fs::read(entries.remove(0))` (clippy::needless_borrows_for_generic_args). No `#[allow]` added.
