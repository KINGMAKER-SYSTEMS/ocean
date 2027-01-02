---
time:      [12:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2925-ocean-floor-an-event-of-a-kind-t-77c996
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor ignores events of an unknown kind instead of reporting a false gap
---

A live frame or replay event with a valid envelope (schema_version 1, parseable cursor, event id, authority ids) but a kind this build lacks now folds as a no-op stand-in that only advances the cursor and marks the event id seen (`replay::ignorable_envelope`, `parse_live_frame`). Malformed frames and unsupported schema versions still surface as a gap.

Validation: `cargo test -p ocean-surface-ui --bin ocean-surface-ui observatory::replay`.
