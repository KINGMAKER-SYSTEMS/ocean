---
time:      [00:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2856-ocean-floor-inspector-add-the-to-a15b29
type:      [feat]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] inspector topology
---

The Ocean Floor execution inspector gains a Topology section (reducer contract §6.1): a parent link and a list of children, each a button that selects that execution. Relatives missing from `state.nodes` show their short id without a link. The lists come from the pure `topology()` in `inspector.rs`; existing stylesheet classes are reused, no new CSS.

Validation: `cargo test --locked -p ocean-surface-ui --bins observatory::inspector`, `cargo fmt -p ocean-surface-ui`.
