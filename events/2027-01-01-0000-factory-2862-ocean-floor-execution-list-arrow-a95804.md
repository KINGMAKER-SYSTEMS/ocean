---
time:      [00:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2862-ocean-floor-execution-list-arrow-a95804
type:      [feat]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] execution list accessibility
---

The Ocean Floor execution list follows reducer contract §9.1/§9.2: each list is a `role="tree"`, each row button a `role="treeitem"` with `aria-level` (depth + 1), `aria-selected`, and `aria-expanded` when it has children; the phase badge carries `aria-label="Phase: Running"` (etc.). ↑/↓ move focus to the previous/next row of the tree; Enter selects through the button's own click. Escape, replay keys and F5 are untouched.

Validation: `cargo test -p ocean-surface-ui --bin ocean-surface-ui observatory::semantic_list`, `cargo check -p ocean-surface-ui --target wasm32-unknown-unknown`, `cargo fmt -p ocean-surface-ui`.
