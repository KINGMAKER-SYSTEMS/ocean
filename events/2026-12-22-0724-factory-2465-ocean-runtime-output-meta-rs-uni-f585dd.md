# Unit-test ShownRanges::single_range() directly

- worktree: factory/2465-ocean-runtime-output-meta-rs-uni-f585dd
- date: 2026-12-22
- time: 0724 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-runtime src/output_meta.rs (#2465)
- validation: `cargo test -p ocean-runtime --lib output_meta` (15 passed); `cargo fmt -p ocean-runtime -- --check` clean

Added one test in the existing `output_meta.rs` tests module that builds `ShownRanges::Single` and `ShownRanges::Split` directly and asserts `single_range()` returns the kept range for Single and `None` for Split, plus the same checks through `Truncation::head` and `Truncation::middle`. No production code changed.
