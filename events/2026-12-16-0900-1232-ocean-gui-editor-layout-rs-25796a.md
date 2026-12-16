# Editor layout word-wrap helper tests (#1232)

- worktree: factory/1232-ocean-gui-shell-editor-layout-rs-25796a
- date: 2026-12-16
- time: 09:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: tests
- area: apps/ocean-surface/crates/ocean-gui/src/shell/editor_layout.rs

Added direct unit tests for floor_char_boundary, splits_editor_word_at,
is_editor_word_character, intersect_ranges, apply_row_delta and
snap_wrap_boundary_to_word_start, including multi-byte input. Production code
is unchanged.

Validation: `cargo test -p ocean-gui editor_layout`.
