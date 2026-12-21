# workflow_graph mark_disconnected round-trip test (#1896)

- worktree: factory/1896-ocean-tui-shell-workflow-graph-r-ca51fb
- date: 2026-12-19
- time: 16:17 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui

Added a unit test in `src/shell/workflow_graph.rs` `mod tests` covering the
`connected` flag round-trip: `replace_snapshot` sets it true, `mark_disconnected`
sets it false while retaining nodes and `active_count()`, and a following
`replace_snapshot` sets it true again. Test-only change.

Validation: `cargo test -p ocean-tui shell::workflow_graph` passed (17 tests);
`cargo fmt -p ocean-tui -- --check` clean; `cargo clippy -p ocean-tui --tests`
reports no findings on the added lines (one pre-existing error at
`workflow_graph.rs:315` reproduces on the clean tree without this change).