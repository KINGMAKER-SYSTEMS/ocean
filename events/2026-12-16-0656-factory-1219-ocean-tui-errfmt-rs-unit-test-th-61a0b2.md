# Direct coverage for TUI error helpers (#1219)

- worktree: factory/1219-ocean-tui-errfmt-rs-unit-test-th-61a0b2
- date: 2026-12-16
- time: 06:56 UTC
- agent: codex-rt (codex) on rt-server-2 (factory run ocean-1219-61a0b2, attempt 1)
- type: tests
- area: platform/ocean-os/crates/ocean-tui/src/shell/errfmt.rs
- validation: `cargo test -p ocean-tui errfmt` passed all 39 matching tests. `cargo check -p ocean-tui` and the file's Rust 2021 formatting check passed.

Added direct tests for all three transport predicates, JSON error messages and URL host extraction. Production code is unchanged.
