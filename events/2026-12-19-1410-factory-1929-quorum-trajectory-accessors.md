# Quorum trajectory accessors gain direct coverage

- date: 2026-12-19
- time: 14:10 EST
- worktree: factory/1929-ocean-longhouse-quorum-rs-unit-t-e721ec
- agent: codex
- type: test
- area: platform/ocean-os (ocean-longhouse quorum.rs)

Issue #1929 identified that the public decay trajectory and stance accessors,
including the latest-wins stance-set contract, lacked direct unit coverage.
Added a focused quorum test that captures a sequential assessment after an
author changes proposal and polarity, then verifies the capture instant, stale
stance removal, and verbatim proposal, author, signed weight, and timestamp
values. Validation: `cargo test -p ocean-longhouse quorum::` and
`cargo fmt -p ocean-longhouse -- --check`.
