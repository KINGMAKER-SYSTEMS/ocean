date: 2026-12-19
time: 15:44 UTC
worktree: factory/1985-ocean-tui-components-pty-pane-rs-19257b
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-tui

Added unit tests for PtyComponent in pty_pane.rs: default is inactive, handle_key and handle_paste return None when unfocused and when focused with no terminal, and body_size clamps to 2 rows x 8 cols and subtracts the border (#1985). Test-only, no shell spawned.

validation: `cargo test -p ocean-tui pty_pane::` run; rustfmt check on the file.
