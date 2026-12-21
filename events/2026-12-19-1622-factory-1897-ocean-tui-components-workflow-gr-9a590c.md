# ocean-tui workflow graph clock_moved tests (#1897)

- worktree: factory/1897-ocean-tui-components-workflow-gr-9a590c
- date: 2026-12-19
- time: 16:22 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui

Added direct unit coverage for the compact-rail repaint gate `clock_moved` in
`shell/components/workflow_graph.rs`: it stays false right after
`mark_clock_painted`, turns true once the elapsed label text changes (one
second, and an hour-scale jump), and stays false while the component is
expanded. Tests build one running agent node through the same
`WorkflowNode` shape the flow-panel tests use.

Validation: `cargo test -p ocean-tui components::workflow_graph` passed
(4 tests, 3 new); `cargo fmt -p ocean-tui -- --check` clean.
