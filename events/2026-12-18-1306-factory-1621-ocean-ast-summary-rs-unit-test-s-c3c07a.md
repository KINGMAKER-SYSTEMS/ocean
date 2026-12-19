# Unit-test select_folded_spans in ocean-ast summary.rs (#1621)

- worktree: factory/1621-ocean-ast-summary-rs-unit-test-s-c3c07a
- date: 2026-12-18
- time: 13:06 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1621-c3c07a, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-ast
- validation: `cargo test --locked -p ocean-ast select_folded_spans` (5 passed, 0 failed), `cargo test --locked -p ocean-ast` (66 passed, 0 failed), `cargo fmt -p ocean-ast -- --check` (passed).

Added direct unit tests (test-only, no production code edits) for `select_folded_spans` in `crates/ocean-ast/src/summary.rs`, the BFS unfold of elidable spans previously only exercised end-to-end through `summarize_code`. The new `select_folded_spans (direct)` section in the existing test module builds a hand-made `ElidableForest` via `ElidableForest::push` (two roots, `root-a` with two children and childless `root-b`) and asserts on the sorted returned indices:
- `unfold_until == 0` short-circuits to the roots only.
- an empty forest returns an empty fold set.
- a generous budget replaces a root by its children in the fold set.
- an `unfold_limit` too small for the first root skips it while the BFS still unfolds the second.
- reaching `unfold_until` stops further unfolding (queued siblings and children stay folded).