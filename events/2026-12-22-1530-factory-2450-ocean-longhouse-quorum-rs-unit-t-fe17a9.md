# Unit-test Stance::effective() directly in ocean-longhouse quorum.rs

- worktree: factory/2450-ocean-longhouse-quorum-rs-unit-t-fe17a9
- date: 2026-12-22
- time: 15:30 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-longhouse quorum (#2450)
- validation: `cargo test --locked -p ocean-longhouse stance_effective`; `cargo fmt -p ocean-longhouse --check`.

Added test-only cases in the `quorum.rs` tests module that call `Stance::effective` directly: non-positive ttl passthrough, full weight at mark time, half at ttl and quarter at two ttl, future `at_ms` clamping, and inhibit weights decaying toward zero keeping their sign. No production code changed.
