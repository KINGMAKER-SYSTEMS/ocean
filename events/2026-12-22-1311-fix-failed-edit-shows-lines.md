# A failed edit shows the lines it should have matched

- worktree: fix/failed-edit-shows-lines
- date: 2026-12-22
- time: 13:11 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-runtime src/tools/edit.rs, tests/tools_smoke.rs
- validation: `cargo test --locked -p ocean-runtime` (617 passed); `cargo clippy --locked -p ocean-runtime --all-targets -- -D warnings`; `cargo fmt --check -p ocean-runtime`; `cargo xtask docs-check`

`edit` said only `old_string not found`, so the model usually read the file again. The error keeps its first sentence and now adds the closest current lines with their numbers and how many lines of `old_string` match, or says that `new_string` is already in the file. An ambiguous match lists the starting lines of the first 10 matches, and a missing file names the absolute path that was tried. The rule stays exact: a near match is shown, never applied. The added lines are limited to 40 lines or 4,000 bytes.
