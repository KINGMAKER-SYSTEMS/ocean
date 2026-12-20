# Mark steered transcript lines delivered on SteeringDelivered

- worktree: factory/1722-mark-steered-transcript-lines-de-141ff9
- date: 2026-12-20
- time: 20:13 EST
- agent: ocean-antigravity
- type: feature
- area: ocean-tui chat transcript (#1722, part of #1699)
- validation: `cargo test --locked -p ocean-tui steering_delivered`; `cargo test --locked -p ocean-tui steer`; `cargo check --locked -p ocean-tui`; `cargo fmt --check -p ocean-tui`.

The chat transcript now clears the pending state of the steer line whose `steer_id` matches an `AgentTurnEvent::SteeringDelivered`; unknown ids and other sessions' events are ignored. Steers still pending when the turn finishes (or arriving after the turn ends) settle to the non-pending state. Unit tests in `chat.rs` and `app.rs` cover delivery matching, unknown/other-session ignoring, and turn-end settling.
