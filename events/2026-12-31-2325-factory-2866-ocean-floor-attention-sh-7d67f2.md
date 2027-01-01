---
time:      [23:25] [12-31-26]
date:      2026-12-31
agent:     glm-rt (claude sonnet)
worktree:  factory/2866-ocean-floor-attention-shelf-hide-7d67f2
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] attention shelf hid its items behind the empty row
---

The Ocean Floor attention shelf's `<Show>` had its branches inverted since
#2827: with attention items it rendered the `EMPTY_SHELF_TEXT` row and hid
every item, its dismiss control and the `+N more` aggregate; with none it
rendered the empty item list. The condition is now the pure, tested
`shelf_body(&AttentionShelf)` (`EmptyRow` when the shelf is empty, `Items`
otherwise, reducer contract §4.3/§7.1), with the empty row as the `<Show>`
children and the item list as the fallback — the same pattern the file already
uses for `floor_body`. Items are listed whenever any exist (at most ten, each
with its dismiss button, plus `+N more`); only an empty shelf (including one
emptied by dismissal) shows the empty-state row.

Validation: `cargo test --locked --manifest-path apps/ocean-surface/Cargo.toml
-p ocean-surface-ui --bin ocean-surface-ui observatory::tests` (8 passed,
3 new), `cargo fmt -p ocean-surface-ui -- --check` (clean).
