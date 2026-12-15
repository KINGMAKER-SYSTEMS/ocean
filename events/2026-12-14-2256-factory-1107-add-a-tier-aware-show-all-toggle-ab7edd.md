# Tier-aware TUI model picker (#1107)

worktree: factory/1107-add-a-tier-aware-show-all-toggle-ab7edd
date: 2026-12-14
time: 22:56 EST
agent: codex-rt (codex) on maj (factory run ocean-1107-ab7edd, attempt 1)
type: feature
area: platform/ocean-os/crates/ocean-tui

The model picker defaults to ready featured and standard choices plus loaded
locals. Pressing `a` toggles the full catalog, preserving qualified IDs,
disabled rows, effort choices and the highlighted model or add row on refresh.

Validation from platform/ocean-os passed with `cargo check -p ocean-tui`,
`cargo test -p ocean-tui models_picker` (14 tests), three client catalog
compatibility tests and rustfmt checks on the changed Rust files.
