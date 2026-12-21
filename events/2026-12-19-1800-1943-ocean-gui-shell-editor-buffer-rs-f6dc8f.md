worktree: factory/1943-ocean-gui-shell-editor-buffer-rs-f6dc8f
date: 2026-12-19
time: 18:00 UTC
agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
type: test
area: ocean-gui

#1943 adds unit tests in shell/editor_buffer.rs for delete_backward/forward,
move_left/right/up/down, move_to_start/end, all_lines, line_count and word_count.

Validation: editor_buffer.rs tests passed (21) via a scratch ropey-only crate; cargo test -p ocean-gui could not build gpui here (no metal toolchain).
