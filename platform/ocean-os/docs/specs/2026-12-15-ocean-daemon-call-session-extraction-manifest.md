# Call sessions, voice turns and task wiring (#1127 and #1128)

Under the [daemon mission](../DAEMON_REFACTOR_MISSION.md), move two contiguous
blocks from `crates/ocean-daemon/src/main.rs` to private sibling `calls.rs`.
Rollback commit `e73a715663ea5599978238e36f8509c1fdabe89d` is the pre-move
tree. Revert the extraction as a unit to restore that boundary.
Independent reviewer pending assignment through AgentsWorld PR review.

## Reservations and voice turns (#1127)

- Expose only `pub(super)` types `DaemonTurnRunner`, `CallSessionReservation`
  and `CallSessionLease`, methods `DaemonTurnRunner::new` and
  `CallSessionLease::await_room_finished`, and functions `begin_call_session`
  and `finish_call_session`. Only the runner's `session_id` field needs parent
  access for characterization. Keep the `ocean_call::TurnRunner::run` and
  `Drop::drop` implementations with their types.
- Depend on parent `AppState`, `build_prompt_control`, `emit_session_changed`,
  session IDs, prompt and permission types, cancellation, UUIDs, shared
  mutex/map storage, `ocean_core` events, tracing, async-trait and anyhow.
- Keep the registry field, `BusSink`, persistence, providers, routes,
  middleware and tests in the parent.
  Preserve all state fields, feature gates, wire shapes and statuses.

## Invariants and checks

Reserve under one lock before dialing and emit one start per generation.
Drop releases only its generation, including on cancellation. An early finish
cannot evict an active owner. No-tap handoff consumes an early finish or waits
for the later one. Preserve lazy per-call voice sessions, cwd selection, manual
permissions, disabled YOLO, zero tools, runtime lease and event ordering.

## Call session task wiring (#1128)

Move exactly three definitions from `crates/ocean-daemon/src/main.rs` to
private sibling `calls.rs`. Only `spawn_call_session` becomes `pub(super)`
for the parent tests. The outbound and webhook callers are local to `calls.rs`. Keep
`state_emit_call_ended` and `call_voice_muted` private under `livekit-tap`.

The parent supplies `AppState` and, for live audio, `BusSink`. The lease and
runner are local to `calls.rs` after #1127. Retain the existing ocean-call token,
tap, session, STT and voice adapters, Tokio task, ocean-protocol clock,
ocean-core events, environment reads and tracing. No dependency changes.

## Invariants and exclusions

- Without the tap, LiveKit configuration, usable STT credentials or a minted
  token, hand the lease to room completion. Keep the live lease inside the
  spawned task through shutdown, failure or cancellation.
- Prefer configured Deepgram only under `deepgram-stt`, otherwise require xAI
  batch STT. Preserve tap identity, voice setup, streaming barge-in and the
  2,000 ms wake gate with exactly `1`, `true` and `TRUE` as mute values.
- Preserve the caller's start event, sink suppression of duplicate publication,
  zero-duration end on tap or streaming connection failure and normal session
  event order. Leave lease bookkeeping, runner, sink, persistence retries,
  demo, HTTP handlers, state fields, routes, middleware, statuses and wire
  formats in place.

## Verification and rollback

Keep parent characterization unchanged. Run `cargo test --locked -p ocean-daemon`
separately with `call_session_ -- --test-threads=1`, `call_runner_` and `router_contract_` for
current source/discovery/guide parity (158 routes, originally 72). Check the daemon separately with
`livekit-tap` and `deepgram-stt`, formatting and `cargo xtask docs-check`.
No provider calls. Full daemon tests and workspace test compilation belong to CI.

To roll back #1128 alone, return the three task definitions to `main.rs`,
restore the lease and live runner imports, remove the parent test import of
`spawn_call_session` and import it from `super` in `calls.rs` for both handlers.
Keep the token, reservation and voice turn definitions in `calls.rs`.
