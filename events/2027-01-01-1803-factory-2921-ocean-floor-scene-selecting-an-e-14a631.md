---
time:      [18:03] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2921-ocean-floor-scene-selecting-an-e-14a631
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor scene scrolls to center the selected station (reducer contract §10.3)
---

Selecting an execution now scrolls `.ocean-floor__viewport` so its station is centered, clamped to the scroll range. Only a change of `selected` scrolls; live events, layout updates and zoom changes do not. Reduced motion scrolls instantly. The centering math is the pure `station_scroll_target` in the new `scene/selection_scroll.rs`, with unit tests. `ScrollToOptions` and `ScrollBehavior` were added to the web-sys features.

Validation: `cargo test --locked -p ocean-surface-ui --bins selection_scroll` (4 passed); `cargo check --locked -p ocean-surface-ui --target wasm32-unknown-unknown` (clean).
