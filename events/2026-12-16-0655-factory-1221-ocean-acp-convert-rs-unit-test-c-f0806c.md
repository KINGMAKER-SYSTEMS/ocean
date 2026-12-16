# ACP conversion helper tests (#1221)

- date: 2026-12-16
- time: 06:55 UTC
- worktree: factory/1221-ocean-acp-convert-rs-unit-test-c-f0806c
- agent: codex-rt (codex)
- type: tests
- area: platform/ocean-os/crates/ocean-acp/src/convert.rs
- validation: `cargo test -p ocean-acp convert` passed all 20 matching tests. `cargo fmt -p ocean-acp -- --check` passed.

Added direct assertions for table escaping order, line endings, JSON cell values, and exact fenced JSON formatting. Production code is unchanged.
