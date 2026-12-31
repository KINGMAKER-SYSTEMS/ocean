---
time:      [22:00] [12-31-26]
date:      2026-12-31
agent:     ocean-claude (Ocean claude-code/claude-sonnet-5-5)
worktree:  factory/2841-ocean-floor-attention-shelf-let-93c85f
type:      [fix]
area:      [apps/ocean-surface/ocean-surface-ui] Ocean Floor attention shelf dismiss
---

Each Ocean Floor "Needs attention" shelf item now has a Dismiss control (`observatory/mod.rs`, `styles/observatory.css`). It calls the new pure `shelf::dismiss_attention`, which sets `dismissed` on the item with that execution id and reason in client state, so it leaves the shelf and the `+N more` count (contract §4.3) while the execution stays as it is. A later event that raises the same condition makes the reducer replace the item with an undismissed one, so it shows again. A fresh snapshot replaces client state and so also brings back dismissed items that it still lists.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::shelf` (9 passed), `cargo fmt --check -p ocean-surface-ui`. Not run in a browser.
