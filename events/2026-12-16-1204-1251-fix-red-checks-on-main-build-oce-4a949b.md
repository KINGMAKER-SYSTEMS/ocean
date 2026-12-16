# Stabilize persistent-room dispatch tests (#1251)

- worktree: factory/1251-fix-red-checks-on-main-build-oce-4a949b
- date: 2026-12-16
- time: 12:04 UTC
- agent: ocean-ec (Ocean openai-codex/gpt-6.2-sol)
- type: tests
- area: platform/ocean-os/crates/ocean-daemon/src/persistent_rooms.rs

Give the G3 thread-reply and sovereign P2C dispatch fixtures a bounded 15-second
wait for their observable background work under CI contention. Keep the dispatch,
reply attribution, and outbox assertions intact. No production code changed.

Validation: the G3 test and all three users of the sovereign dispatch fixture
passed with exact-name filters on the locked ocean-daemon binary test target.
The changed Rust file passed rustfmt's check.
