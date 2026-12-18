# ocean-tui workflow_graph.rs: direct unit tests for parse_time

- worktree: factory/1527-ocean-tui-workflow-graph-rs-unit-ffc3f7 (off main 6c6678be)
- date/time: 2026-12-17 23:38 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1527-ffc3f7)
- type: test
- area: platform/ocean-os/crates/ocean-tui (workflow graph projection)

- `crates/ocean-tui/src/shell/workflow_graph.rs` tests module: added four direct unit tests for the
  private `parse_time` helper, which previously had only indirect coverage via graph building.
  A `Z` timestamp parses; a `+02:00` offset converts to the equivalent UTC instant; fractional
  seconds survive; empty and non-RFC3339 input (`"2026-12-17 10:00:00"`, `"yesterday"`) returns
  None. Test-only change, no production code edits (issue #1527).
- Validation: `cargo test -p ocean-tui parse_time` from platform/ocean-os — 4 passed, 0 failed;
  `rustfmt --check --edition 2021` clean on the changed file.
