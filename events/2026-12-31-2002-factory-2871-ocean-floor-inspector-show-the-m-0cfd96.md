---
time:      [20:02] [12-31-26]
date:      2026-12-31
agent:     glm-rt (claude-code/claude-sonnet)
worktree:  factory/2871-ocean-floor-inspector-show-the-m-0cfd96
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] inspector Model fact reroute target
---

The Ocean Floor inspector's Model fact now shows the model reroute target per reducer contract §6.1: a pure `model_label(&ExecutionState)` in the new child module `observatory/inspector/model.rs` renders "alias → rerouted to target" when both are set, "rerouted to target" when the snapshot carried no alias, the alias alone without a reroute, and "not projected" when neither is set. The Model `<dd>` calls it instead of reading `model_alias` alone, so `ExecutionState.model_rerouted_to` is no longer ignored by the inspector. Unit tests cover all four cases in `model.rs`; `inspector.rs` declares `mod model;` and stays net shorter (two scale cases of the duration-format test merged into one).

Validation: `cargo test --locked -p ocean-surface-ui observatory::inspector` (13 passed), `cargo fmt --check -p ocean-surface-ui`, `cargo clippy --locked -p ocean-surface-ui --bins` (clean; one pre-existing `type_complexity` warning in `daemon.rs`).
