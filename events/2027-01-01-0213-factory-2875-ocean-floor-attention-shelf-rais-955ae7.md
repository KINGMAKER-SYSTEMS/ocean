---
time:      [02:13] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2875-ocean-floor-attention-shelf-rais-955ae7
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor reducer attention sources (contract section 4.2)
---

The reducer now raises the attention items section 4.2 names: permission denied (Critical), phase change to Error (Critical), ExecutionFinished Finished (Low), DaemonStarted (Info), StreamReset (High), and StreamGap or a cursor jump (High, interrupted). PermissionResolved removes only that execution's permission-wait item and keeps its other items. The shelf dismissal test now uses a contiguous cursor, since a jump now raises its own gap item.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory` (94 passed); `cargo fmt -p ocean-surface-ui -- --check`.
