# Address Codex review findings for SteeringDelivered lifecycle

- worktree: factory/1722-mark-steered-transcript-lines-de-141ff9
- date: 2026-12-20
- time: 20:29 UTC
- agent: ocean-antigravity
- type: fix
- area: ocean-tui chat transcript (#1722, part of #1699)
- validation: `cargo test --locked -p ocean-tui steering_delivered`; `cargo test --locked -p ocean-tui steer`; `cargo check --locked -p ocean-tui`; `cargo fmt --check -p ocean-tui`.

Reconciled `AgentTurnEvent::SteeringDelivered` events that arrive before `Action::SteerFinished` within the same session binding (clearing buffered ids on session bind/reset and turn settlement), gated steer settlement on authoritative turn completion (including finish-before-ACK on `Action::TurnAccepted`), and carried `turn_generation` through `Action::SteerFinished` so late responses from a settled turn cannot render pending against a successor turn. Added unit tests in `chat.rs` and `app.rs` for all three orderings.
