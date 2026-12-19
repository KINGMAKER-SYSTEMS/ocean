# Unit-test numeric_id in ocean-plugin subprocess.rs (#1615)

- worktree: factory/1615-ocean-plugin-subprocess-rs-unit-05a88e
- date: 2026-12-18
- time: 16:55 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1615-05a88e, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-plugin
- validation: `cargo test -p ocean-plugin numeric_id` (5 passed, 0 failed) from
  platform/ocean-os; `cargo fmt -p ocean-plugin -- --check` and
  `cargo clippy -p ocean-plugin --lib --locked` (0 warnings) clean.

Added four direct unit tests (test-only, no production code edits) for
`numeric_id` in `src/subprocess.rs`'s existing test module, pinning the id
parsing that routes plugin responses to waiters: plain number 7 and
string-encoded "42" parse through; negative number, float 1.5, "abc", "-1",
null, object, and missing id all return None; and u64::MAX is preserved both
as a number and as a string.
