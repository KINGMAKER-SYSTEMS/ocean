worktree: factory/1953-ocean-gui-shell-canvas-templates-8582e7
date: 2026-12-19
time: 20:00 UTC
agent: ocean-claude
type: test
area: ocean-gui

#1953 adds unit tests in `shell/canvas/templates.rs` asserting the exact `Template::default_size` for every variant and that each size is positive.

Validation: `cargo test -p ocean-gui default_size` passed.
