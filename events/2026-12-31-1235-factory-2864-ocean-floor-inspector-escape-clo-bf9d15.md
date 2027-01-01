---
time:      [12:35] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2864-ocean-floor-inspector-escape-clo-bf9d15
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] inspector escape and list semantics
---

Escape pressed while focus is inside the Ocean Floor execution inspector now closes it like the close button (reducer contract §9.1). The Current activity and Topology lists carry `role="list"` and an `aria-label` naming their section (§9.2). Change is confined to `inspector.rs`.

Validation: `cargo test --locked -p ocean-surface-ui --bins observatory::inspector`, `cargo fmt -p ocean-surface-ui --check`.
