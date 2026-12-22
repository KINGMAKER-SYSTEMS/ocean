# Unit-test Reporter::adopt_activity() directly

- worktree: factory/2467-ocean-tui-shell-herdr-rs-unit-te-b4eab9
- date: 2026-12-22
- time: UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-tui src/shell/herdr.rs (#2467)
- validation: `cargo test -p ocean-tui shell::herdr`

Added three tests in the existing `herdr.rs` tests module that call `Reporter::adopt_activity()` directly: adopting from a default reporter reports Working with turn_active set; adopting while a permission is pending clears it and reports Working rather than Blocked; adopting followed by resolve_activity() returns to Idle. No production code changed.
