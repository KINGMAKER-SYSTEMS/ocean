time:      [00:00] [01-01-27]
date:      2027-01-01
agent:     ocean-glm (Ocean glm/glm-5.4)
worktree:  factory/2840-ocean-floor-execution-list-runni-2d7ae4
type:      [feature]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] semantic list activity pills
---

Running rows in the Ocean Floor semantic list now carry compact activity pills per reducer contract §5.3: one `🔧 tool_name` per tool in flight, `⚠️ permission` while a permission waits, `🔄 model_name` after a model reroute. Terminal rows show none. The pill list is built by the pure `activity_pills::activity_pills`; `node_detail` no longer folds the first tool or the permission wait into the detail text and now shows the phase only.

The reducer records the target of `ModelRerouted` in a new `ExecutionState::model_rerouted_to` (the attention item is unchanged); snapshot, replay and the other projections initialise it to `None`. Rows render the pills in a new `ocean-floor__activity-pills` slot before the phase label (`styles/observatory.css`), and the row key includes the pills so a tool starting, finishing or a reroute redraws the row.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::` (72 passed), `cargo fmt --check -p ocean-surface-ui`.
