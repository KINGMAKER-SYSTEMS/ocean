# editor crumb and mouse-row mapper tests (#1894)

- worktree: factory/1894-ocean-tui-components-editor-rs-u-121a3c
- date: 2026-12-19
- time: 16:22 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui

Added direct unit coverage in the editor component's existing test module for
`EditorComponent::crumb` ("no file" without tabs, the root-relative path for a
file under the root, and the full path for one outside it) and the mouse-row
mappers: with no tabs both return None, and after a real full-frame draw with
the cursor deep in the file, `selection_row_for_screen` maps only in-body rows
to `selection_top` + offset while `nearest_selection_row` saturates chrome-edge
drags to the first/last painted body row. Test-only; no behavior change.

Validation: `cargo test -p ocean-tui components::editor` passed (19 tests) and
`cargo fmt -p ocean-tui -- --check` is clean.
