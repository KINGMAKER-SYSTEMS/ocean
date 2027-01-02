---
time:      [13:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2930-ocean-floor-inspector-a-selected-d84412
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor inspector shows the empty-inspector text when the selected execution was evicted
---

A selected execution missing from `state.nodes` used to leave a blank aside. The inspector now shows "Select an execution from the list to inspect its details." (reducer contract §6.2) with a close button that clears the selection. Code lives in `inspector/empty.rs`.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::inspector`.
