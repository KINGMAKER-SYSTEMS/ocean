# Unit-test compare_mtime_desc_path_asc in ocean-walker lib.rs (#1410)

- worktree: factory/1410-ocean-walker-unit-test-compare-m-e7fe03
- date: 2026-12-17
- time: 12:02 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-walker
- validation: `cargo test --locked -p ocean-walker compare_mtime` — 1 passed, 0 failed

Added `compare_mtime_desc_path_asc_orders_newest_first_then_missing_then_paths`
to `lib.rs`'s test module, the first test to exercise the comparator behind
`WalkRank::MtimeDescPathAsc`. Pairwise assertions pin each ordering arm: newer
mtime before older (Less one way, Greater the other), `Some(mtime)` before
`None`, equal mtimes falling back to `display_path` ascending, and equal
mtime/display pairs falling back to `native_relative_path` ascending. A
hand-built seven-entry `CollectedEntry` array sorted with the comparator then
asserts the full result order: newest mtime first, tiebroken entries in
display then native path order, the older timed entry next, and both missing
mtime entries last in path order. No production lines changed.
