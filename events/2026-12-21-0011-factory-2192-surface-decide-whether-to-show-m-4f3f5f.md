# Surface shows model_rerouted and account_switched in the status line

- worktree: factory/2192-surface-decide-whether-to-show-m-4f3f5f
- time: 00:11
- date: 2026-12-21
- agent: ocean-api
- type: feature
- area: apps/ocean-surface/crates/ocean-surface-ui (daemon.rs)
- issue: KINGMAKER-SYSTEMS/ocean#2192

## Change

The Surface now shows a status-only line for the daemon's `model_rerouted` and
`account_switched` events, on the live turn only (gated on `active_turn_id`).
Both names are in `AGENT_EVENT_NAMES` and the drift-guard expected set. The line
is cleared by the next text, thinking, tool, turn start or turn finish. Neither
event joins the `activity_revision` or `sync_pending` suppression sets.

## Validation

- `cargo test -p ocean-surface-ui --locked --bin ocean-surface-ui -- rerouted account_switched agent_event_names reroute_notice`: all pass (9 tests).
- `cargo clippy -p ocean-surface-ui --locked --bin ocean-surface-ui --tests`: no warnings from the changed lines (one pre-existing unused-import warning in the test module).
