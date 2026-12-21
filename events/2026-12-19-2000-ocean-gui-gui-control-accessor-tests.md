worktree: factory/1956-ocean-gui-shell-gui-control-rs-u-4edff5
date: 2026-12-19
time: 20:00 UTC
agent: ocean-claude
type: test
area: ocean-gui

#1956 adds unit tests in `shell/gui_control.rs` calling `active_region_label`,
`active_pane` and `component_count_in_region` directly.

Validation: `cargo test -p ocean-gui gui_control` passed.
