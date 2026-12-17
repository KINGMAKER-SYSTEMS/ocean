# Test ObservatoryStore::earliest_available_cursor (#1364)

- worktree: factory/1364-ocean-observatory-store-rs-test-e3561c
- date: 2026-12-17
- time: 03:45 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-observatory/tests/store.rs

Added `earliest_available_cursor_tracks_the_durable_log`: a fresh store
returns cursor 0, appended events return the first cursor (1), and after
`apply_retention` prunes the old prefix it returns the first surviving cursor
(3), greater than `retention_boundary()` (2). Test-only.

Validation: `cargo test -p ocean-observatory --test store earliest_available_cursor`; `rustfmt --check` on the test file.
