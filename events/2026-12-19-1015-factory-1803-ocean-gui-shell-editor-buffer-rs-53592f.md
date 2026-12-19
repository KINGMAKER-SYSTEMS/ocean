# Unit-test set_selection_range, utf16_selection_range, line_column_for_char_offset and mark_dirty/mark_saved in ocean-gui editor_buffer.rs (#1803)

- worktree: factory/1803-ocean-gui-shell-editor-buffer-rs-53592f
- date: 2026-12-19
- time: 10:15 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: apps/ocean-surface/crates/ocean-gui
- validation: `cargo test --locked -p ocean-gui shell::editor_buffer::tests` — 14 passed, 0 failed (link needed local dev-name symlinks to the installed libxcb/libxkbcommon runtime libs via RUSTFLAGS -L into factory scratch; no repo change); `rustfmt --edition 2024 --check` on the file clean

Added six tests to `editor_buffer.rs`'s existing test module, the first to call
the buffer's selection, UTF-16 and dirty-marker helpers directly.
`set_selection_range_normalises_reversed_and_clamps_offsets` pins the
normalisation: `7..3` becomes `3..7` with the cursor at the end, `5..50`
clamps to `5..len_chars`, and `reversed: true` keeps the range but parks the
cursor at its start.
`set_selection_range_collapses_empty_range_to_cursor` pins the collapse:
an empty range clears the anchor so there is no selection and the cursor
sits on the given offset.
`utf16_selection_range_converts_surrogate_pairs_and_reports_reversed` pins
the UTF-16 projection over a non-BMP char: on `a😀b` the emoji (chars
`1..2`) maps to UTF-16 `1..3` both forward and reversed, with the reversed
flag tracking the anchor, the whole buffer maps to `0..4`, and with no
selection the range collapses to `cursor..cursor` in UTF-16 units.
`line_column_for_char_offset_maps_offsets_and_clamps_past_end` pins the
line/column mapping on `alpha\nbeta`: offset 0 and the newline itself stay on
line 0, offset 6 opens line 1, and both the end offset and an out-of-range
`99` clamp to the final `line: 1, column: 4`.
`mark_dirty_and_mark_saved_toggle_is_dirty_idempotently` pins the marker
toggle: `mark_dirty` dirties a saved buffer, a second `mark_dirty` leaves
`state_marker` untouched (idempotent), `mark_saved` clears `is_dirty`, and
dirtying again advances to a fresh marker. No production lines changed.
