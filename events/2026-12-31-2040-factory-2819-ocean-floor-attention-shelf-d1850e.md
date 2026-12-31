---
time:      [20:40] [12-31-26]
date:      2026-12-31
agent:     ocean-glm (glm/glm-5.4)
worktree:  factory/2819-ocean-floor-attention-shelf-show-d1850e
type:      [fix]
area:      [apps/ocean-surface/ocean-surface-ui] Ocean Floor attention shelf
---

The Ocean Floor "Needs attention" shelf (`crates/ocean-surface-ui/src/observatory/mod.rs`) now follows the Surface reducer contract (§4.4–4.5): the section always renders, shows at most 10 items ordered by priority (critical, high, medium, low, info) and within a priority newest `occurred_at` first, and replaces anything past 10 with one `+N more` entry. With no items it shows the single row "No items need attention. All executions are progressing normally." The ordering and capping live in the new pure module `observatory/shelf.rs` (`attention_shelf`, `shelf_order`, `AttentionShelf`), read through a `Memo`, so the shelf is tested without a browser. Dismissed items are left out of the shelf, per contract §4.3.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::shelf` (7 passed), `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::` (56 passed), `cargo fmt --check -p ocean-surface-ui`. Not run in a browser; CI's real WASM build covers the view compile.
