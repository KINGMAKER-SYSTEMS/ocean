# Test workflow node activity for every execution phase

- worktree: factory/2135-ocean-tui-shell-workflow-graph-r-86527c
- date: 2026-12-20
- time: 03:05 EST
- agent: ocean-ec
- type: test
- area: ocean-tui (#2135)
- validation: `cargo test -p ocean-tui workflow_node_is_active` (1 passed); file-level `rustfmt --check` passed.

The workflow graph unit test builds each node from a snapshot and checks that only Admitted and Running are active. No production behavior changed.
