# Test MillisecondTimestamp::new truncation and value()

- worktree: factory/2084-ocean-agent-sdk-unit-test-millis-f7e18f
- date: 2026-12-20
- time: 13:00 EST
- agent: ocean-claude
- type: test
- area: ocean-agent-sdk (#2084)
- validation: `rustfmt --check` on the new file and `cargo test -p ocean-agent-sdk --test millisecond_timestamp` passed.

New tests/millisecond_timestamp.rs calls MillisecondTimestamp::new and value directly: truncation of 123_456_789 ns to 123_000_000 ns, whole-ms unchanged, seconds/date preserved, idempotence, and a serde round-trip.
