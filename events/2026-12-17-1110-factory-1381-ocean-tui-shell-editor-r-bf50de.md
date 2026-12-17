# Unit-test EditorTab cursor movement and scroll clamping (#1381)

- worktree: factory/1381-ocean-tui-shell-editor-rs-unit-t-bf50de
- date: 2026-12-17
- time: 11:10 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui shell::editor`

Added six tests to the `editor.rs` test module covering `EditorTab::move_cursor`
and `scroll_lines`: column clamping when crossing shorter lines, left-wrap at
column 0 (and no wrap on row 0), row clamping at both buffer edges, viewport
scroll following the cursor up and down, `scroll_lines` bounds (0 ..
lines.len() - viewport_h, zero-height viewport), and character-count column
clamping on a multibyte line. No production lines changed.
