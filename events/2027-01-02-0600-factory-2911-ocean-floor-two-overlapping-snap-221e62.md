---
time:      [06:00] [01-02-27]
date:      2027-01-02
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2911-ocean-floor-two-overlapping-snap-221e62
type:      [fix]
area:      [apps/ocean-surface] Ocean Floor snapshot fetches no longer share one live-event buffer (#2911)
---

The live-event buffer held during a snapshot fetch moves into `observatory/adapter/snapshot_buffer.rs`, owned by one fetch through a token (`begin`, `push`, `take`). A Refresh while a snapshot is in flight, or during a resync, is skipped instead of replacing the buffer, so no buffered event is dropped and the snapshot that lands no longer moves the cursor back. A failed fetch flushes its own buffer; `fail()` no longer touches it.

Validation: `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui observatory::adapter` (11 passed), `cargo fmt --check`, `cargo clippy` (only an existing warning in daemon.rs).
