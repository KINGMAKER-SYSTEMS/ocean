# Extract room search and prefs URL builders with tests

- worktree: factory/2314-ocean-surface-ui-room-attention-1827b6
- date: 2026-12-21
- time: 18:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: refactor + test
- area: apps/ocean-surface/crates/ocean-surface-ui/src/room_attention.rs
- validation: `cargo test -p ocean-surface-ui room_` (new URL tests pass).

`search_room` and `put_prefs` now build URLs through `room_search_url` and `room_prefs_url`, with unchanged output, and unit tests cover trimming, encoding of the query and key, `limit=50`, and the `/prefs` suffix.
