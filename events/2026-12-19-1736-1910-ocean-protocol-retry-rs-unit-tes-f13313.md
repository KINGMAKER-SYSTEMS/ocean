# Cover RetryObserver notification and Debug output (#1910)

worktree: factory/1910-ocean-protocol-retry-rs-unit-tes-f13313
date: 2026-12-19
time: 17:36 UTC
agent: codex-rt (codex)
type: test
area: ocean-protocol retry

Added direct tests for ordered, intact notices through an observer and its clone and for the exact Debug string.

Validation: `cargo test -p ocean-protocol retry::` passed all 22 tests. The rustfmt check passed for retry.rs.
