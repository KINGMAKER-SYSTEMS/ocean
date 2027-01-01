---
time:      [09:15] [01-01-27]
date:      2027-01-01
agent:     ocean-glm (Ocean glm/glm-5.4)
worktree:  factory/2883-ocean-floor-refresh-while-live-f-6e673f
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor refresh keeps the events that arrive during the snapshot fetch
---

`ObservatoryClient` (`crates/ocean-surface-ui/src/observatory/adapter.rs`) now holds the live events the stream delivers while a refresh snapshot is in flight in a bounded buffer (512, oldest dropped) and, when the snapshot lands, resets to it and folds the buffered events above its watermark in cursor order through the new `reconcile_snapshot`, per reducer contract §3.8. Before, the snapshot moved the cursor back to its watermark, the next live event read as a gap, and the floor went degraded and lost its in-flight tools and permission wait. A failed fetch releases the held events onto the current state instead of dropping them. Only `adapter.rs` changed: not `reducer.rs` (#2875), `observatory/mod.rs` (#2868), `semantic_list.rs` (#2882) or `inspector.rs` (#2873).

Validation: `cargo test --locked -p ocean-surface-ui observatory::adapter` (6 passed, 4 new), `cargo fmt --check -p ocean-surface-ui`, `cargo clippy --locked -p ocean-surface-ui --target wasm32-unknown-unknown -- -D warnings -A clippy::type_complexity` and the same for `--tests`; the allowance is for the `planner_turn_id` type in `daemon.rs` that is already on main (#2812), not for this change.
