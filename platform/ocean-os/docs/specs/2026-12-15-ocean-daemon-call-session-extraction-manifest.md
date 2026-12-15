# Call sessions and voice turns (#1127)

Under the [daemon mission](../DAEMON_REFACTOR_MISSION.md), move one contiguous
block from `crates/ocean-daemon/src/main.rs` to private sibling `calls.rs`.
Rollback commit `e73a715663ea5599978238e36f8509c1fdabe89d` is the pre-move
tree. Revert the extraction as a unit to restore that boundary.
Independent reviewer pending assignment through AgentsWorld PR review.

## Boundary

- Expose only `pub(super)` types `DaemonTurnRunner`, `CallSessionReservation`
  and `CallSessionLease`, methods `DaemonTurnRunner::new` and
  `CallSessionLease::await_room_finished`, and functions `begin_call_session`
  and `finish_call_session`. Only the runner's `session_id` field needs parent
  access for characterization. Keep the `ocean_call::TurnRunner::run` and
  `Drop::drop` implementations with their types.
- Depend on parent `AppState`, `build_prompt_control`, `emit_session_changed`,
  session IDs, prompt and permission types, cancellation, UUIDs, shared
  mutex/map storage, `ocean_core` events, tracing, async-trait and anyhow.
- Keep the registry field, `BusSink`, dial/webhook handlers, task spawning,
  persistence, providers, routes, middleware and tests in the parent.
  Preserve all state fields, feature gates, wire shapes and statuses.

## Invariants and checks

Reserve under one lock before dialing and emit one start per generation.
Drop releases only its generation, including on cancellation. An early finish
cannot evict an active owner. No-tap handoff consumes an early finish or waits
for the later one. Preserve lazy per-call voice sessions, cwd selection, manual
permissions, disabled YOLO, zero tools, runtime lease and event ordering.

Run separate locked daemon filters `call_runner_`, `call_session_` and
`router_contract_` (158 routes today, up from the original 72), check `livekit-tap` and `deepgram-stt`
separately, format touched Rust and run `cargo xtask docs-check`. No live calls.
CI gates include `cargo test -p ocean-daemon` and `cargo check --workspace --tests`.
