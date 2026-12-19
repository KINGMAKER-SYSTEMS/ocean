# ocean-tui workflow_graph.rs unit tests for apply_command selection wrap and has_active (#1806)

- worktree: factory/1806-ocean-tui-shell-workflow-graph-r-b790f8
- date: 2026-12-19
- time: 10:14 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1806-b790f8, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui shell::workflow_graph::tests` passed (16 passed, 0 failed), including the four new tests; `cargo fmt -- --check crates/ocean-tui/src/shell/workflow_graph.rs` passed; `cargo clippy --locked -p ocean-tui` finished with only the two pre-existing warnings (client.rs is_multiple_of, workflow_graph.rs:315 collapsible if in untouched production code).

Test-only change: four unit tests in the `#[cfg(test)]` module of `platform/ocean-os/crates/ocean-tui/src/shell/workflow_graph.rs` calling `WorkflowGraph::apply_command` and `has_active` directly via the existing `node`/`snapshot` fixture helpers — `MoveSelection` on an empty graph keeps selection at 0 (positive and negative deltas); with three nodes `MoveSelection(-1)` from 0 wraps to index 2 and `MoveSelection(4)` wraps to index 1 (verified by execution id, since snapshots sort by id); `Orbit`/`Pan`/`Zoom` each move the camera off default and `ResetView` restores every `Camera` field to `Camera::new()`; `has_active` stays false for an all-Finished snapshot and turns true once a snapshot contains a Running node. No production code changed.
