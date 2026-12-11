# Dispatch approved mail with fail-closed quota (#555)

- date: 2026-12-10
- time: 23:44 EST
- worktree: factory/555-dispatch-approved-mail-with-a-da-8d6403
- agent: codex (codex)
- type: feature
- area: platform/ocean-os/crates/ocean-daemon, platform/ocean-os/crates/ocean-store

Add a daemon-only mail transport send seam and durable dispatch reservations.
Sending is disabled by default, refuses an absent transport, atomically rechecks
the current approved immutable draft and live room-agent authority, and applies
a per-mailbox cap across rooms for each UTC calendar day. Reservations prevent
duplicate sends after concurrency, retries, or ambiguous provider outcomes;
delivery is recorded only after provider confirmation.

## Validation

- `cargo test --locked -p ocean-daemon --bin ocean-daemon
  room_mail_dispatch::tests -- --test-threads=1`: passed (2 tests).
