# Restore Longhouse turn-preparation ordering guard (#694)

- date: 2026-12-11
- time: 05:51 UTC
- worktree: factory/694-update-longhouse-turn-preparatio-6fcdde
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os/crates/ocean-daemon

Reviewed the three production call sites. Update the textual guard for
registration-aware legacy handlers, asynchronous handle attachment, and
agent-turn cwd resolution. Count preparation and application calls in the
production source, retaining the raw-prompt ranking, guided application,
permit-owned task, event/runtime ordering and display-title assertions.
Also pin the agent session lease and lifecycle scope before preparation.
Production behavior is unchanged.

## Validation

- `cargo test --locked -p ocean-daemon tests::longhouse_turn_preparation_call_sites_and_order_are_exact`: passed on Ubuntu (1 passed, 0 failed).
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --tests`: passed with existing warnings.
- No workflow changes: removal of the exact test from the #682 skip list
  belongs to the separately authorized CI change.
