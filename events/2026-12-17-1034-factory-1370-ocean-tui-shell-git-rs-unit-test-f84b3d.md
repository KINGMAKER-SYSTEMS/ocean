# Unit-test parse_hunks (#1370)

- worktree: factory/1370-ocean-tui-shell-git-rs-unit-test-f84b3d
- date: 2026-12-17
- time: 10:34 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui shell::git::tests`

Added seven unit tests for `parse_hunks` in `crates/ocean-tui/src/shell/git.rs`'s existing test module: added hunks (`@@ -0,0 +1,3 @@` marks rows 0-2), modified hunks (`@@ -5,2 +5,2 @@` marks rows 4-5), count-less headers (`@@ -7 +7 @@` defaults to one Modified row), deleted hunks (`@@ -10,3 +9,0 @@` marks the row before), new-start-0 deletions (`+0,0` clamps to row 0 without underflow), non-`@@` diff lines ignored, and multiple hunks combining into one map. No production lines changed.
