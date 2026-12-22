# Unit-test prune_through in ocean-observatory store.rs

- worktree: factory/2413-ocean-observatory-store-rs-unit-3f0a15
- date: 2026-12-22
- time: 15:00 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: ocean-os ocean-observatory store.rs (#2413)
- validation: `cargo test --locked -p ocean-observatory --lib store::tests` (3 passed); rustfmt.

Added a `#[cfg(test)] mod tests` to `store.rs` that calls `prune_through` directly: boundary 0 is a no-op, pruning through 3 then 5 archives `from_cursor` as previous boundary + 1 and advances the `retention_boundary` watermark, and a boundary with no remaining rows returns 0 without a new archive row. No production code changed.
