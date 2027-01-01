---
time:      [02:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2884-ocean-floor-scene-freeze-all-ope-64a5f2
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor scene motion freeze and canvas role
---

`observatory/scene.rs`: added pure `motion_frozen(integrity, prefers_reduced_motion)` (reduced motion or `integrity.veils_floor()`) and fed it to `draw_station`, so permission pulse, actor typing/bob/blink/wave, tool-port scroll, console glow/scroll/caret and the walk-in stop during Gap, Stale and other veiled states (reducer contract §10.1). Time-dependent values moved into small pure fns used by the draw code and covered by native tests. The canvas now has `role="presentation"` with `aria-hidden="true"` (§9.2). Live and Historical motion is unchanged.

Validation: `cargo test -p ocean-surface-ui observatory::scene`, `cargo fmt`, `cargo clippy -p ocean-surface-ui`.
