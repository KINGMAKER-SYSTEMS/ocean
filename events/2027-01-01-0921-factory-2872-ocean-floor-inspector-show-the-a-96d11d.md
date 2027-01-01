---
time:      [09:21] [01-01-27]
date:      2027-01-01
agent:     glm-rt (claude sonnet)
worktree:  factory/2872-ocean-floor-inspector-show-the-a-96d11d
type:      [feature]
area:      [apps/ocean-surface] Ocean Floor inspector aggregate-view notice for overflow executions
---

The Ocean Floor inspector now answers reducer contract §6.3: when the selected
execution is one the semantic list collapsed into its aggregate row (past
`VISIBLE_ROW_CAP`), it renders the aggregate-view notice in a
`<p role="status">` instead of full details, keeping the inspector head with
its heading, the '✕' close button and the Escape handling. The check lives in
the new pure child module `observatory/inspector/aggregate.rs`
(`is_in_aggregate_view` + the notice constant + unit tests over 520-node,
under-cap and unknown-id cases); the head markup moved into a shared
`inspector_head` helper so both bodies render it once. The layout is computed
only while the inspector has a selection, never on unselected renders. The
surface devlog's observatory section names the new module and its test
command. `observatory/mod.rs`, `semantic_list.rs` and `observatory.css` are
untouched (left to #2868 and #2867).

Validation: `cargo test -p ocean-surface-ui observatory::inspector` (18 passed,
0 failed) and `... observatory::semantic_list` (10 passed, 0 failed);
`cargo fmt -p ocean-surface-ui -- --check` clean after one reflow;
`cargo clippy -p ocean-surface-ui` reports only the pre-existing
`type_complexity` warning in `crates/ocean-surface-ui/src/daemon.rs:2477`.
