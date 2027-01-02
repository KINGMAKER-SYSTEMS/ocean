---
time:      [12:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2916-ocean-floor-reducer-on-a-gap-fla-201be6
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor reducer gap handling (contract §3.6)
---

Cursor jumps and explicit `StreamGap` events now share `mark_gap_interrupted`: existing shelf items are flagged interrupted, active nodes lose tools and pending permissions, and integrity becomes Gap. `StreamGap` also records its from/to cursors in `ObservatoryState::gap_range`.

Validation: `cargo test -p ocean-surface-ui --bins observatory::reducer` (14 passed); `cargo clippy -p ocean-surface-ui --bins` clean.
