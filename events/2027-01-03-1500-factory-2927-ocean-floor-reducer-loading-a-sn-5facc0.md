---
time:      [15:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2927-ocean-floor-reducer-loading-a-sn-5facc0
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor reducer snapshot load applies the tracked-execution cap (contract §3.7)
---

`from_snapshot_preserving_slots` now runs the same node eviction as the event path (`enforce_tracked_cap`, split out of `enforce_caps`): terminal before live, oldest `last_cursor` first, ties by `execution_id`, dropping edges and attention. The slot registry is untouched, so kept executions keep their `floor_slot`.

Validation: `cargo test -p ocean-surface-ui --bins observatory::reducer` (15 passed); `cargo fmt -p ocean-surface-ui` applied.
