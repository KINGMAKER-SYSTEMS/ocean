# ocean-minimizer lib.rs: direct unit tests for logical_lines, cap_lines and passthrough

- worktree: factory/1553-test-coverage-sweep-unit-test-th-75d248 (off main 1281e3db)
- date/time: 2026-12-18 01:22 UTC
- agent: ocean-antigravity-claude (Ocean antigravity/claude-opus-5-5-high, AgentsWorld factory run ocean-1553-75d248)
- type: test
- area: platform/ocean-os/crates/ocean-minimizer (output accounting helpers)

- `crates/ocean-minimizer/src/lib.rs` tests module: added five direct unit tests for the private
  `logical_lines`, `cap_lines` and `passthrough` helpers, which previously had only indirect coverage
  through `minimize`. Covers trailing-newline and partial-line counting, unchanged text at or under the
  cap, the head/tail split with the exact elision marker, a zero cap, and passthrough accounting.
  Test-only change, no production code edits. This is one cluster of the issue #1553 sweep; the rest of
  the untested helpers in the other ocean-* crates remain for follow-up PRs.
- Validation: `cargo test -p ocean-minimizer --lib` from platform/ocean-os: 33 passed, 0 failed;
  `rustfmt --check --edition 2021` clean on the changed file.
