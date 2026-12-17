# ocean-walker lib.rs: unit-test is_relative_ancestor, compare_depth_first_paths and is_under_pruned_relative_dir (#1347)

- worktree: factory/1347-ocean-walker-lib-rs-unit-test-is-5a46bb
- date: 2026-12-17
- time: 0213 UTC
- agent: qwen4 (Ocean codex/qwen4-35b-a3b, AgentsWorld factory run ocean-1347-5a46bb, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-walker/src/lib.rs

Added three direct unit tests in the existing `tests` module pinning the walk-relative
ancestor rule (`is_relative_ancestor`: empty root is an ancestor of every non-root entry,
self and partial-segment prefixes are not ancestors), depth-first ordering
(`compare_depth_first_paths`: descendants sort before parents, siblings stay lexical) and
pruned-directory membership (`is_under_pruned_relative_dir`, including the empty pruned
list). No production code changed. Test-only change.

Validation: `cd platform/ocean-os && cargo test -p ocean-walker relative`.
