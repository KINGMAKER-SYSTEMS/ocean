# Unit-test touch_recency() directly

- worktree: factory/2436-ocean-hashline-snapshot-rs-unit-1a0716
- date: 2026-12-22
- time: 0722 UTC
- agent: claude (claude sonnet)
- type: test
- area: ocean-os ocean-hashline src/snapshot.rs (#2436)
- validation: `cargo test -p ocean-hashline touch_recency` (3 passed)

Added three tests in the existing `snapshot.rs` tests module that call `SnapshotStore::touch_recency` directly: a retouch of a, b, a leaves recency [a, b] with no duplicate; touching a third path evicts the oldest path (b) from both `recency` and `versions` at `new(2, _)`; `new(0, _)` clamps to one surviving path. No production code changed.
