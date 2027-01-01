---
time:      [00:00] [01-01-27]
date:      2027-01-01
agent:     ocean-claude (claude-code/claude-sonnet-5-5)
worktree:  factory/2842-ocean-floor-a-daemon-without-obs-b18c6e
type:      [fix]
area:      [apps/ocean-surface/crates/ocean-surface-ui/src/observatory] unsupported-daemon state
---

A snapshot answer of 404/405/501, or an error code saying the observatory feature is off, now classifies as `FetchError::Unsupported` (pure, in `replay.rs`). `apply_fetch_error` sets the new `IntegrityState::Unsupported` and the contract §7.4 message, and the connect loop stops retrying; Refresh starts over. Network failures and other HTTP errors still read as disconnected; a missing replay route stays "replay unavailable".

Validation: `cargo test --locked -p ocean-surface-ui --bins observatory::` (64 passed), `cargo fmt -p ocean-surface-ui`.
