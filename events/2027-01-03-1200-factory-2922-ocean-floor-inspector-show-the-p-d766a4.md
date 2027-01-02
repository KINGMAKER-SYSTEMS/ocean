---
time:      [12:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2922-ocean-floor-inspector-show-the-p-d766a4
type:      [feat]
area:      [apps/ocean-surface] Ocean Floor inspector shows Parent and Turn identity facts
---

The inspector facts list now includes Parent (short id, "none" for a root) and Turn (short id, "not projected" when empty), per reducer contract §6.1. Label logic lives in `inspector/identity.rs`.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::inspector`.
