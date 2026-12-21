# Correlate steer requests with expected_turn_id and observed turn settlement

- worktree: factory/1722-mark-steered-transcript-lines-de-141ff9
- date: 2026-12-20
- time: 20:35 UTC
- agent: ocean-antigravity
- type: fix
- area: ocean-tui steer correlation & chat transcript (#1722, part of #1699)
- validation: `cargo test --locked -p ocean-tui steering_delivered`; `cargo test --locked -p ocean-tui steer`; `cargo test --locked -p ocean-tui turn_finished`; `cargo test --locked -p ocean-tui turn_started`; `cargo test --locked -p ocean-tui adopt`; `cargo check --locked -p ocean-tui`; `cargo fmt --check -p ocean-tui`.

Passed the active turn's `RequestId` (`App::active_request_id`) as `expected_turn_id` in `DaemonClient::steer_session` so a late steer HTTP request cannot be accepted into a successor turn's inbox and rendered non-pending before delivery. Tracked `observed_turn_id` from `AgentTurnEvent::TurnStarted` in `ChatComponent` so `turn_finished_resolves_activity` and `TurnFinished` settlement ignore late unrelated finishes even for adopted turns with no local `pending_submission_id`. Added unit tests in `client.rs`, `chat.rs`, and `app/tests/steering_delivered.rs`.
