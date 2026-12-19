# ocean-context okf.rs: unit-test is_present (#1625)

- worktree: factory/1625-ocean-context-okf-rs-unit-test-i-e1a063
- date: 2026-12-18
- time: 13:06 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1625-e1a063, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-context
- validation: `cargo test --locked -p ocean-context --lib okf` (21 passed, 0 failed) and `rustfmt --check --edition 2021 crates/ocean-context/src/okf.rs` (passed).

Added direct unit tests (test-only, no production code edits) for `is_present` in `crates/ocean-context/src/okf.rs`:
- `is_present_treats_null_blank_and_empty_as_absent`: `null`, `""`, `"  \t\n"`, and `[]` are absent.
- `is_present_accepts_everything_else`: `"x"`, `[null]`, `{}`, `0`, and `false` are present.
Previously the predicate was only exercised indirectly through `validate`.
