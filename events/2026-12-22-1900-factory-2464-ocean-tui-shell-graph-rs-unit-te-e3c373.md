# Unit-test ProjectGraph bounds3d() and neighbors_of_selected() directly

- worktree: factory/2464-ocean-tui-shell-graph-rs-unit-te-e3c373
- date: 2026-12-22
- time: 19:00 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-tui src/shell/graph.rs (#2464)
- validation: `cd platform/ocean-os && cargo test -p ocean-tui shell::graph`

Added six tests in the existing `mod tests` of `shell/graph.rs` that call `bounds3d()` and `neighbors_of_selected()` directly: `None` for an empty graph, min == max for one node, per-axis extremes for mixed-sign coordinates, an empty neighbor set without edges, outgoing and incoming edges, and edges that do not touch the selected node. No production code changed.
