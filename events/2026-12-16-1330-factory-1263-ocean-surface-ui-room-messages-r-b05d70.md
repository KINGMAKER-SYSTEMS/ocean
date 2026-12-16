# ocean-surface-ui room_messages wire_time and local_time_at_offset tests (#1263)

- worktree: factory/1263-ocean-surface-ui-room-messages-r-b05d70
- date: 2026-12-16
- time: 13:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: apps/ocean-surface/crates/ocean-surface-ui/src/room_messages.rs

Added direct tests for `wire_time` (T/t separators, kept offset, rejected
space separator, short and garbage input) and `local_time_at_offset` (zero,
+330, -300, midnight crossings both ways, non-UTC input normalised, overflow
returns None). No production change.

Validation: `cargo test -p ocean-surface-ui room_messages`; rustfmt check.
