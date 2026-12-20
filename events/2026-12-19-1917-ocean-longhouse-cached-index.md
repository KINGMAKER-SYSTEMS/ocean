# Pin the default-roots cached index

- worktree: factory/1917-ocean-longhouse-prepare-rs-unit-486904
- date: 2026-12-19
- time: 17:40 UTC
- agent: codex
- type: test
- area: ocean-longhouse (#1917)
- validation: `cargo test --locked -p ocean-longhouse --lib prepare::tests` passed (94 passed, 1 ignored); `cargo fmt --check -p ocean-longhouse` and `cargo clippy --locked -p ocean-longhouse --lib -- -D warnings` passed.

The test calls `cached_index()` directly and verifies that it shares the default-roots cache entry until `clear_index_cache()` forces a fresh entry.
