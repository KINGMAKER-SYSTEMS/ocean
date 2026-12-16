# Observatory scene helper tests (#1186)

- worktree: factory/1186-ocean-surface-ui-observatory-sce-29ba48
- date: 2026-12-16
- time: 04:32 UTC
- agent: codex-rt (codex)
- type: tests
- area: Ocean Surface UI / Observatory

Added five browser-free tests for proxy offsets, station labels, phase classes,
permission and phase colors, and ordered cubicle corners. Drawing code is unchanged.

Validation: rustfmt passed for scene.rs. In `cargo test -p ocean-surface-ui`,
all 1,170 unit tests passed, including the five new tests. The unrelated
room_details_drawer integration test failed because it expects "none" where
the base branch uses "No workspace bound".
