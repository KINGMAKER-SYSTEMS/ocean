---
time:      [16:00] [01-03-27]
date:      2027-01-03
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2933-ocean-floor-inspector-with-nothi-b5b821
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor inspector stays in place with the empty text when nothing is selected in the wide layout
---

With executions on the floor and nothing selected, the wide inspector now shows "Select an execution from the list to inspect its details." (reducer contract §6.2) without a close button. The compact/coarse-pointer overlay (§8.2, query `(max-width: 760px), (pointer: coarse)`) stays hidden until something is selected, and an empty floor still hides it (§7.1). The decision is the pure `inspector/layout.rs::inspector_visible`.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::inspector`.
