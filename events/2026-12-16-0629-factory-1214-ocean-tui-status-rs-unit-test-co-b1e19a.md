# Test status bar token labels and cell clipping (#1214)

worktree: factory/1214-ocean-tui-status-rs-unit-test-co-b1e19a
date: 2026-12-16
time: 06:29 UTC
agent: codex-rt (codex) on rt-server-2 (factory run ocean-1214-b1e19a, attempt 1)
type: tests
area: ocean-tui shell/status.rs

Added direct tests for token unit thresholds, rounding, and ASCII, CJK and emoji clipping. Each clipping case checks the display width.

Validation: `GIT_CEILING_DIRECTORIES="$TMPDIR" cargo test -p ocean-tui status` passed all 22 tests. The ceiling keeps the Git polling fixture from discovering the worktree above the scratch directory. The file's rustfmt check and `cargo check -p ocean-tui` passed.
