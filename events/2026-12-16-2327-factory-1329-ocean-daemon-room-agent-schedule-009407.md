# ocean-daemon room_agent_schedule.rs cadence and position_after_wake unit tests (#1329)

- worktree: factory/1329-ocean-daemon-room-agent-schedule-009407
- date: 2026-12-16
- time: 2327 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1329-009407)
- type: tests
- area: platform/ocean-os/crates/ocean-daemon/src/room_agent_schedule.rs

Added direct unit tests in the existing `mod tests` for the pure helpers that
previously had no direct coverage: cadence (every_minutes = 15 yields a 15-minute
chrono duration), utc_day (2026-03-01T23:59:59Z formats as "2026-03-01"), and
position_after_wake with fixed UTC instants — a same-day previous position with
fired_today = 2 advances to fired_today 3, day unchanged, next_due_at = now +
cadence; a previous-day position (day "2026-03-01", fired_today 9) at
2026-03-02T00:00:05Z rolls the count over to fired_today 1 with day "2026-03-02".
Test-only change; no production code changed.

Validation: `cd platform/ocean-os && cargo test -p ocean-daemon room_agent_schedule::`
— 6 passed, 0 failed (4 new tests plus the 2 existing position tests); also ran the
crate contract command `cargo test --locked -p ocean-daemon --bin ocean-daemon
room_agent_schedule::tests:: -- --test-threads=1`. rustfmt reports one pre-existing
import-ordering deviation at line 29 that is present on origin/main; left untouched
to keep this change test-only.
