# Unit-test round_all_errors and round_signature directly

- worktree: factory/2414-ocean-runtime-repeat-guard-rs-un-760df0
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-runtime repeat_guard (#2414)
- validation: `cargo test --locked -p ocean-runtime --lib repeat_guard` (7 passed); rustfmt.

Added test-only cases in `repeat_guard.rs` calling `round_all_errors` and `round_signature` directly: empty slice, assistant tail, all-error and mixed rounds, no trailing results, identical rounds equal, and differing arguments, tool name, is_error or result text.
