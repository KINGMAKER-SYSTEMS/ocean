# Unit-test cursor_candidate_is_newer_than_stale_mirror directly

- worktree: factory/2399-ocean-daemon-room-federation-rs-11c542
- date: 2026-12-22
- time: 07:16 UTC
- agent: ocean-api (Ocean anthropic/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-daemon room_federation.rs (#2399)
- validation: `cargo test -p ocean-daemon cursor_candidate_is_newer_than_stale_mirror`; `cargo fmt -p ocean-daemon --check`.

Added a test-only module in `room_federation.rs` calling `cursor_candidate_is_newer_than_stale_mirror` directly: `(None, 5)` is false, `(Some(4), 5)` true, `(Some(5), 5)` and `(Some(6), 5)` false, `(Some(0), u64::MAX)` true.
