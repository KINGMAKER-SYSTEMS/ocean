# Unit-test rail draw_empty (#2051)

worktree: factory/2051-ocean-tui-shell-rail-rs-unit-tes-b6b187
date: 2026-12-19
time: 22:00 UTC
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-tui

Added rail.rs tests for draw_empty: zero-width/height body draws nothing, short message centered on the middle row, long message truncated to body width.

Validation: `cargo test -p ocean-tui shell::rail` passed.
