time: 2026-12-14 19:10 UTC
agent: codex (codex)
worktree: factory/1007-models-add-a-local-model-from-th-551afa
type: repair
area: Ocean daemon model catalog response tests

Updated the model catalog shape assertions for the additive `pull_peers` field.
The default response is pinned to expose the field as null until clients opt in.

Validation from platform/ocean-os:
- `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_list_preserves_picker_shape_and_readiness_fields -- --exact` — 1 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon tests::model_catalog_lists_discovered_tool_models_and_round_trips_selection -- --exact` — 1 passed.
