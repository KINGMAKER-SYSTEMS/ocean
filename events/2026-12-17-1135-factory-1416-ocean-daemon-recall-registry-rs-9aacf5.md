# Unit-test cast_recall_vote and remove_recall_tally (#1416)

- worktree: factory/1416-ocean-daemon-recall-registry-rs-9aacf5
- date: 2026-12-17
- time: 11:35 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-daemon
- validation: `cargo test --locked -p ocean-daemon recall_registry` — 6 new recall_registry::tests passed (10 matched in total), 0 failed

Added a `#[cfg(test)] mod tests` to `recall_registry.rs` with six tests: distinct
voters reaching the threshold, same voter not double-counted, separate tallies per
title_id, `remove_recall_tally` resetting a title, removing an unknown title as a
no-op, and a poisoned mutex still allowing `cast_recall_vote`. No production
lines changed.
